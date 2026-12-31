use core::fmt::{self, Debug, Display};
use core::{iter, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::StreamExt;
use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgAdvisoryLockGuard;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};
use tokio::time::{Instant, sleep, timeout};

use super::Declaration;
use super::backfill::{Backfill, Batch};
use super::catalog::{Catalog, Compatibility, Id, Scope, Work};
use super::changes::{Blocks, Disposition, Effect, Mode, Step};
use super::renames::Limitation;
use super::versions::{LOCK, Records, SCHEMA, State, Version};
use crate::errors::PostgresError;
use crate::hazards::Hazard;
use crate::installation::{LOCK_TIMEOUT, QualifiedName};
use crate::partitions::{Partitioning, Table};
use crate::roles::Login;
use crate::server::{SESSION_SETTINGS, Server, execute, literal, milliseconds};
use crate::statistics;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RUN_SETTINGS: &[(&str, &str)] = &[("check_function_bodies", "off")];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROPOSALS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub needed_bytes: u64 = 0,
    pub unmeasured: BTreeSet<String> = BTreeSet::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub database: String,
    pub version: String,
    pub is_new: bool,
    pub live: String,
    pub target: String,
    pub installation: Vec<String> = Vec::new(),
    pub steps: Vec<Step> = Vec::new(),
    pub(crate) stages: Vec<String>,
    pub hazards: BTreeSet<Hazard> = BTreeSet::new(),
    pub dispositions: BTreeMap<Id, Disposition> = BTreeMap::new(),
    pub compatibility: BTreeMap<String, Compatibility>,
    pub(crate) kept_for: BTreeSet<String> = BTreeSet::new(),
    pub adopted: BTreeSet<Id> = BTreeSet::new(),
    pub space: Space = Space { .. },
    pub partitions: BTreeMap<String, String>,
    #[serde(skip)]
    pub limitations: Vec<Limitation>,
    pub fired_triggers: BTreeSet<Id> = BTreeSet::new(),
}

impl Proposal {
    pub fn statements(&self) -> impl Iterator<Item = String> { chain!(self.installation.iter().cloned(), self.steps.iter().map(Step::to_string), self.partitions.values().cloned()) }

    pub fn effects(&self) -> impl Iterator<Item = &Effect> + Clone { self.steps.iter().flat_map(|step| &step.effects) }

    fn stage(&self, state: &State) -> String { state.stage(&(&state.records.excluded | &self.adopted)) }

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.database), reason) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Review {
    Files,
    Unchanged,
    Changes(Box<Proposal>),
}

// --- [APPROVALS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub lock_timeout: Duration = LOCK_TIMEOUT,
    pub patience: Duration = Duration::from_mins(1),
    pub standstill: Duration = Duration::from_mins(10),
}

#[derive(Debug, Clone)]
pub(crate) struct Environment {
    pub(crate) scope: String,
    pub(crate) inputs: String,
}

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Approved<'spec> {
    #[deref]
    pub(crate) proposal: Proposal,
    pub(crate) declaration: Declaration<'spec>,
    pub(crate) login: Login<'spec>,
    pub(crate) environment: Environment,
    pub(crate) records: Records,
    pub(crate) declared: Option<Catalog>,
}

impl Approved<'_> {
    pub fn has_changes(&self) -> bool { !self.records.versions.contains_key(&self.version) || self.statements().next().is_some() }

    pub(crate) fn position(&self, state: &State) -> Result<usize, PostgresError> {
        let is_recorded = state.records.versions == self.records.versions && state.records.excluded == self.records.excluded;
        let stage = self.stage(state);
        self.stages.iter().position(|reached| *reached == stage).filter(|_| is_recorded).ok_or_else(|| self.refused("changed after its schema was compared with the declared one"))
    }

    fn remaining(&self, position: usize, live: &Catalog) -> impl Iterator<Item = (&Step, Budget)> {
        let is_blocking = |step: &Step| step.effects.iter().any(|effect| effect.blocks != Blocks::Nothing);
        let invalid = live.unusable_indexes().cloned().collect::<BTreeSet<_>>();
        let is_due = move |place: usize, step: &Step| place + 1 >= position || matches!(&step.mode, Mode::Index(index) if invalid.contains(index));
        self.steps.iter().enumerate().filter(move |(place, step)| is_due(*place, step)).map(move |(_, step)| match Budget::from(&step.mode) {
            Budget::Whole if !is_blocking(step) => (step, Budget::Waits),
            budget => (step, budget),
        })
    }

    fn confirm(&self, reached: &State, declared: &Catalog) -> Result<(), PostgresError> {
        if self.stages.last() == Some(&self.stage(reached)) {
            return Ok(());
        }
        let left = reached.changes(declared, &(self.declaration.needed_versions | &self.kept_for), &self.adopted).map_err(|conflict| self.refused(conflict))?;
        left.is_empty().ok_or_else(|| self.refused(format_args!("got other changes while its schema did, and still differs from the declared one: {left}")))
    }
}

#[cfg(not(feature = "docker"))]
impl Environment {
    async fn observe(&self, connection: &mut PgConnection) -> Result<(State, String), PostgresError> {
        let state = State::read_within(connection, self.scope.clone()).await?;
        let basis = super::digest([self.inputs.clone(), state.digest()]);
        Ok((state, basis))
    }
}

// --- [PROGRESS]

#[derive(Debug, Clone, Copy)]
pub struct Progress<'run> {
    pub step: &'run Step,
    pub position: usize,
    pub total: usize,
    pub event: Event<'run>,
}

#[derive(Debug, Clone, Copy)]
pub enum Event<'run> {
    Started,
    Batch(&'run Batch),
    Blocked(&'run [statistics::Session]),
    Completed,
}

// --- [SESSIONS]

pub struct Session<'session> {
    owner: PgAdvisoryLockGuard<&'session mut PgConnection>,
    companion: &'session mut PgConnection,
    backend: i32,
    role: String,
    database: String,
    limits: Limits,
    patience: Duration,
    report: &'session (dyn Fn(Progress<'_>) + Sync),
}

impl Debug for Session<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Session").field("database", &self.database).field("role", &self.role).field("backend", &self.backend).finish_non_exhaustive()
    }
}

impl<'session> Session<'session> {
    pub async fn open(owner: &'session mut PgConnection, companion: &'session mut PgConnection, limits: Limits, report: &'session (dyn Fn(Progress<'_>) + Sync)) -> Result<Self, PostgresError> {
        let settings = chain!(SESSION_SETTINGS, RUN_SETTINGS).map(|(name, value)| format!("set_config({}, {}, false)", literal(name), literal(value))).join(", ");
        let entering = format!("SELECT pg_backend_pid(), current_user::text, current_database()::text, {settings}");
        let enter = async |connection: &mut PgConnection| sqlx::query_as::<_, (i32, String, String)>(AssertSqlSafe(entering.clone())).fetch_one(connection).await;
        let ((backend, role, database), (other, ..)) = (enter(&mut *owner).await?, enter(&mut *companion).await?);
        (backend != other).ok_or_else(|| {
            let reason = "is reached through a pooler that gives both connections of a schema change one session, where the lock on the schema needs its own. State the address of the server";
            PostgresError::refused(format_args!("database `{database}`"), reason)
        })?;
        execute(&mut *owner, format!("SET synchronous_commit = local; SET lock_timeout = {}", setting(limits.patience))).await?;
        let started = Instant::now();
        let (locked, blockers) = watched(LOCK.acquire(owner), limits.lock_timeout / 2, &mut *companion, backend, &|_| ()).await;
        let mut owner = locked.map_err(|failure| failed_statement(&database, "SELECT pg_advisory_lock", failure.into(), blockers))?;
        execute(owner.as_mut(), "SET lock_timeout = 0".to_owned()).await?;
        Ok(Self { owner, companion, backend, role, database, limits, patience: limits.patience.saturating_sub(started.elapsed()), report })
    }

    pub async fn run(&mut self, steps: impl IntoIterator<Item = &Step>) -> Result<(), PostgresError> { self.perform(steps.into_iter().map(|step| (step, Budget::from(&step.mode)))).await }

    pub(crate) async fn settle(mut self, approved: &Approved<'_>, preparation: Option<&Step>) -> Result<(), PostgresError> {
        let Approved { environment, declaration: Declaration { partitions, needed_versions, .. }, .. } = approved;
        if let Some(declared) = &approved.declared {
            let (state, basis) = environment.observe(&mut *self.companion).await?;
            let planned = approved.records.versions.get(&approved.version);
            let is_done = state.settled(&approved.version, &basis, needed_versions).is_some_and(|recorded| preparation.is_none() || planned != Some(recorded));
            if !is_done {
                let position = approved.position(&state)?;
                let preparing = preparation.filter(|_| position == 0).map(|step| (step, Budget::Waits));
                self.perform(preparing).await?;
                SCHEMA.reconcile(self.owner.as_mut()).await?;
                self.perform(approved.remaining(position, &state.catalog)).await?;
                let (reached, basis) = environment.observe(&mut *self.companion).await?;
                approved.confirm(&reached, declared)?;
                self.record(approved, declared, basis).await?;
            }
        }
        self.add_partitions(partitions).await
    }

    async fn record(&mut self, approved: &Approved<'_>, declared: &Catalog, basis: String) -> Result<(), PostgresError> {
        let Declaration { needed_versions, former_versions, .. } = approved.declaration;
        let deferred = approved.dispositions.values().filter_map(Disposition::hazard).cloned().collect();
        let version = Version { interface: declared.interface(), basis, approved: deferred, kept_for: approved.kept_for.clone() };
        let mut transaction = self.owner.as_mut().begin().await?;
        execute(&mut transaction, "SET LOCAL synchronous_commit TO DEFAULT".to_owned()).await?;
        let excluded = approved.records.excluded.union(&approved.adopted).filter(|id| declared.get(id).is_none()).cloned().collect();
        Records::settle(&mut transaction, &approved.version, &version, &excluded, needed_versions, former_versions).await?;
        Ok(transaction.commit().await?)
    }

    // --- [STEPS]

    async fn perform<'step>(&mut self, steps: impl IntoIterator<Item = (&'step Step, Budget)>) -> Result<(), PostgresError> {
        let steps = steps.into_iter().collect_vec();
        let formats = sqlx::query_scalar::<_, String>(include_str!("formats.sql")).bind(&self.role).fetch_optional(&mut *self.companion).await?;
        if let Some(formats) = formats {
            execute(self.owner.as_mut(), formats.clone()).await?;
            execute(&mut *self.companion, formats).await?;
        }
        let (observer, total) = (self.report, steps.len());
        for (position, &(step, budget)) in iter::zip(1.., &steps) {
            let report = |event: Event<'_>| observer(Progress { step, position, total, event });
            report(Event::Started);
            let advanced = self.advance(step, budget, &report).await;
            advanced.map_err(|failure| failure.with_remaining_steps(steps.iter().skip(position - 1).map(|(step, _)| *step)))?;
            report(Event::Completed);
        }
        Ok(())
    }

    async fn advance(&mut self, step: &Step, budget: Budget, report: &(dyn Fn(Event<'_>) + Sync)) -> Result<(), PostgresError> {
        let Step { mode, statements, .. } = step;
        match mode {
            Mode::Alone | Mode::Index(_) => {
                let running = async |session: &mut Self| {
                    for statement in statements {
                        session.send(slice::from_ref(statement), budget, report).await?;
                    }
                    Ok::<_, Halt>(())
                };
                match (self.persist(running).await, mode, statements.as_slice()) {
                    (Err(failure), Mode::Index(_), [discard, _]) =>
                        PostgresError::cleaned(Err(failure), self.persist(async |session| session.send(slice::from_ref(discard), budget, report).await).await),
                    (settled, ..) => settled,
                }
            }
            Mode::Transaction(_) | Mode::Build => self.persist(async |session| session.send(statements, budget, report).await).await,
            Mode::Backfill { relation, columns } => {
                let Self { companion, database, limits, .. } = self;
                let mut backfill = Backfill::new(relation, columns, limits.lock_timeout);
                backfill.run(companion, limits.standstill, |batch| report(Event::Batch(batch))).await.map_err(|failure| match failure {
                    PostgresError::Filling { .. } => failure,
                    failure => failed_statement(database, step, failure, Vec::new()),
                })
            }
        }
    }

    async fn persist(&mut self, mut attempt: impl AsyncFnMut(&mut Self) -> Result<(), Halt>) -> Result<(), PostgresError> {
        let mut pauses = ExponentialBuilder::default().with_min_delay(self.limits.lock_timeout).with_jitter().without_max_times().build();
        loop {
            let started = Instant::now();
            let contended = match attempt(self).await {
                Err(Halt::Contended(failure)) => failure,
                Err(Halt::Failed(failure)) => break Err(failure),
                Ok(()) => break Ok(()),
            };
            let next = pauses.next().and_then(|pause| Some((pause, self.patience.checked_sub(started.elapsed() + pause)?)));
            let Some((pause, patience)) = next else { break Err(contended) };
            self.patience = patience;
            sleep(pause).await;
        }
    }

    async fn send(&mut self, statements: &[String], budget: Budget, report: &(dyn Fn(Event<'_>) + Sync)) -> Result<(), Halt> {
        let Self { owner, companion, backend, database, limits: Limits { lock_timeout, .. }, .. } = self;
        let started = Instant::now();
        let mut answers = sqlx::raw_sql(AssertSqlSafe(budget.message(statements, *lock_timeout))).fetch_many(owner.as_mut());
        let (mut begun, mut blocking) = (0_usize, Vec::new());
        loop {
            let limit = if budget == Budget::Whole { lock_timeout.saturating_sub(started.elapsed()) } else { *lock_timeout };
            let (answer, blockers) = watched(answers.next(), limit / 4, companion, *backend, report).await;
            blocking = if blockers.is_empty() { blocking } else { blockers };
            match answer {
                Some(Ok(answer)) => begun += usize::from(answer.right().is_some_and(|row| row.try_column(Budget::MARK).is_ok())),
                Some(Err(failure)) => {
                    let failure = PostgresError::from(failure);
                    let blockers = if failure.kind() == ErrorKind::ResourceBusy { blocking } else { Vec::new() };
                    let statement = statements.get(begun.saturating_sub(1)).map_or("COMMIT", String::as_str);
                    let failure = failed_statement(database, statement, failure, blockers);
                    let is_spent = budget == Budget::Whole && started.elapsed() >= *lock_timeout / 2;
                    let is_cancelled = failure.code() == Some("57014") && !is_spent;
                    break Err(if is_cancelled { Halt::Failed(failure) } else { failure.into() });
                }
                None => break Ok(()),
            }
        }
    }

    // --- [PARTITIONS]

    async fn add_partitions(&mut self, partitions: &BTreeMap<QualifiedName, Partitioning>) -> Result<(), PostgresError> {
        for (name, partitioning) in partitions {
            let table = Table::read(&mut *self.companion, name, partitioning).await?;
            let table = table.map_err(|refusal| PostgresError::refused(format_args!("table `{name}` of database `{}`", self.database), refusal))?;
            for partition in &table.missing {
                let creation = table.creation(partition, self.limits.lock_timeout);
                self.persist(async |session| Ok(execute(session.owner.as_mut(), creation.clone()).await.map_err(PostgresError::from)?)).await?;
            }
        }
        Ok(())
    }
}

// --- [BUDGETS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Budget {
    Alone,
    Unlimited,
    Waits,
    Whole,
}

impl From<&Mode> for Budget {
    fn from(mode: &Mode) -> Self {
        match mode {
            Mode::Alone | Mode::Index(_) | Mode::Backfill { .. } => Self::Alone,
            Mode::Build => Self::Unlimited,
            Mode::Transaction(Work::Definition) => Self::Whole,
            Mode::Transaction(Work::Scan | Work::Build | Work::Rewrite | Work::Backfill) => Self::Waits,
        }
    }
}

impl Budget {
    const MARK: &str = "next statement";

    fn message(self, statements: &[String], lock_timeout: Duration) -> String {
        let limit = setting(lock_timeout);
        let mark = match self {
            Self::Alone => return statements.concat(),
            Self::Unlimited => "true".to_owned(),
            Self::Waits => format!("set_config('lock_timeout', '{limit}', true)"),
            Self::Whole => format!("set_config('statement_timeout', greatest(1, ceil({limit} - 1000 * extract(epoch FROM clock_timestamp() - now())))::int::text, true)"),
        };
        let mark = format!("SELECT {mark} AS \"{}\"", Self::MARK);
        iter::once(mark.as_str()).chain(statements.iter().flat_map(|statement| [statement.as_str(), mark.as_str()])).join("\n;\n")
    }
}

enum Halt {
    Contended(PostgresError),
    Failed(PostgresError),
}

impl From<PostgresError> for Halt {
    fn from(failure: PostgresError) -> Self { if failure.kind() == ErrorKind::ResourceBusy { Self::Contended(failure) } else { Self::Failed(failure) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn setting(limit: Duration) -> u128 { milliseconds(limit).clamp(1, i32::MAX.unsigned_abs().into()) }

fn failed_statement(database: &str, statement: impl Display, source: PostgresError, blockers: Vec<statistics::Session>) -> PostgresError {
    PostgresError::SchemaApply { database: database.to_owned(), statement: statement.to_string(), source: Box::new(source), blockers, remaining: Vec::new() }
}

async fn watched<T>(running: impl Future<Output = T>, within: Duration, companion: &mut PgConnection, backend: i32, report: &(dyn Fn(Event<'_>) + Sync)) -> (T, Vec<statistics::Session>) {
    const INTERVAL: Duration = Duration::from_secs(1);
    let mut running = pin!(running);
    let (mut wait, mut blocking) = (within, Vec::<statistics::Session>::new());
    loop {
        if let Ok(ended) = timeout(wait, running.as_mut()).await {
            break (ended, blocking);
        }
        let found = blockers(companion, backend).await.unwrap_or_default();
        let is_news = !found.is_empty() && found.iter().map(|session| session.pid).ne(blocking.iter().map(|session| session.pid));
        is_news.then(|| report(Event::Blocked(&found)));
        (wait, blocking) = if found.is_empty() { (within, blocking) } else { (within.max(INTERVAL), found) };
    }
}

async fn blockers(connection: &mut PgConnection, backend: i32) -> Result<Vec<statistics::Session>, sqlx::Error> {
    const YIELDING: &str = "SELECT pg_cancel_backend(pid) FROM pg_stat_progress_vacuum WHERE started_by = 'autovacuum' AND pid = ANY($1)";
    let pids = sqlx::query_scalar::<_, Vec<i32>>("SELECT pg_blocking_pids($1)").bind(backend).fetch_one(&mut *connection).await?;
    drop(sqlx::query(YIELDING).bind(&pids).execute(&mut *connection).await);
    if pids.is_empty() { Ok(Vec::new()) } else { statistics::Session::read(connection, &pids).await }
}

impl Server<'_> {
    pub(crate) async fn settle_schema(&self, approved: &Approved<'_>, preparation: Option<&Step>, report: &(dyn Fn(Progress<'_>) + Sync)) -> Result<(), PostgresError> {
        let Approved { login: Login { user, password }, declaration, .. } = approved;
        let options = self.login(user, password, &approved.database).maintenance_options(Duration::ZERO)?.extra_float_digits(None);
        let settling = self.with_cluster(&approved.database, async |companion| {
            let running = self.with_options(options, async |connection| {
                let opened = Session::open(connection, companion, declaration.limits, report).await;
                let session = opened.map_err(|failure| failure.with_remaining_steps(approved.steps.iter()))?;
                session.settle(approved, preparation).await
            });
            running.await
        });
        settling.await
    }

    pub async fn schema_compatibility(&self, database: &str, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, PostgresError> {
        let scope = Scope { reserved: self.reserved_schemas, .. };
        self.with_cluster(database, async |connection| Ok(State::read(connection, &scope).await?.compatibility(versions))).await
    }
}

pub(crate) async fn change(connection: &mut PgConnection, database: &str, statement: &str) -> Result<(), PostgresError> {
    execute(connection, statement.to_owned()).await.map_err(|source| failed_statement(database, statement, source.into(), Vec::new()))
}
