use core::fmt::{self, Debug, Display};
use core::{iter, ops::Deref, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::StreamExt;
use itertools::{Itertools, chain};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgAdvisoryLockGuard;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};
use tokio::time::{Instant, sleep, timeout};

use super::backfill::{Backfill, Batch, Outcome};
use super::catalog::{Catalog, Compatibility, Id, Scope, Work};
use super::changes::{Blocks, Changes, Disposition, Effect, Extent, Retention, Step};
use super::digest;
use super::installation;
use super::renames::Limitation;
use super::versions::{LOCK, Records, SCHEMA, Version};
use crate::errors::PostgresError;
use crate::hazards::Hazard;
use crate::installation::{LOCK_TIMEOUT, QualifiedName};
use crate::partitions::{Partitioning, Table};
use crate::server::{Server, execute, milliseconds};
use crate::statistics;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RUN_SETTINGS: &[(&str, &str)] = &[("check_function_bodies", "off")];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub catalog: Catalog,
    pub records: Records,
}

impl State {
    pub async fn read(connection: &mut PgConnection, scope: &Scope<'_>) -> Result<Self, PostgresError> {
        Ok(Self { catalog: Catalog::read(&mut *connection, scope).await?, records: Records::read(connection).await? })
    }

    #[must_use]
    pub fn compatibility(&self, versions: &BTreeSet<String>) -> BTreeMap<String, Compatibility> {
        let (database, renamed) = (self.catalog.interface(), self.records.renamed());
        let judged = |version: &String| self.records.interface(version).map_or(Compatibility::Unrecorded, |interface| interface.compatibility(&database, &renamed));
        versions.iter().map(|version| (version.clone(), judged(version))).collect()
    }

    pub(crate) fn stage(&self) -> String { digest([self.catalog.stage(), serde_json::json!(self.records.renames).to_string()]) }

    pub(crate) fn settled(&self, version: &str, basis: &str, needed_versions: &BTreeSet<String>) -> Option<&Version> {
        self.records.versions.get(version).filter(|recorded| recorded.basis == basis && recorded.kept_for.is_subset(needed_versions))
    }
}

// --- [PROPOSALS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Steps {
    pub before: Vec<Step> = Vec::new(),
    pub changes: Changes,
    pub after: Vec<Step> = Vec::new(),
}

impl Steps {
    pub fn iter(&self) -> impl Iterator<Item = &Step> + Clone { chain!(&self.before, &self.changes.steps, &self.after) }

    #[must_use]
    pub const fn is_empty(&self) -> bool { self.before.is_empty() && self.changes.steps.is_empty() && self.after.is_empty() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RehearsedStep {
    pub extents: Vec<Extent>,
    pub(crate) reached: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Space {
    pub needed_bytes: u64,
    pub unmeasured: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub database: String,
    pub version: String,
    pub is_new: bool,
    pub live: String,
    pub installation: Vec<String>,
    pub steps: Steps,
    pub rehearsal: Vec<RehearsedStep>,
    pub partitions: BTreeMap<QualifiedName, String>,
    pub limitations: Vec<Limitation>,
    pub fired_triggers: BTreeSet<Id>,
}

impl Proposal {
    #[must_use]
    pub const fn hazards(&self) -> &BTreeSet<Hazard> { &self.steps.changes.hazards }

    #[must_use]
    pub const fn dispositions(&self) -> &BTreeMap<Id, Disposition> { &self.steps.changes.dispositions }

    #[must_use]
    pub const fn compatibility(&self) -> &BTreeMap<String, Compatibility> { &self.steps.changes.compatibility }

    pub fn statements(&self) -> impl Iterator<Item = String> { chain!(self.installation.iter().cloned(), self.steps.iter().map(Step::to_string), self.partitions.values().cloned()) }

    pub fn extents(&self) -> impl Iterator<Item = &Extent> { self.rehearsal.iter().flat_map(|step| &step.extents) }

    #[must_use]
    pub fn space(&self) -> Space {
        let written = |step: &[Extent], work| step.iter().filter(|extent| extent.effect.work == work).filter_map(|extent| extent.bytes).sum::<u64>();
        let (_, needed_bytes) = self.rehearsal.iter().fold((0, 0), |(kept, peak), RehearsedStep { extents, .. }| {
            let kept = kept + written(extents, Work::Backfill);
            (kept, peak.max(kept + written(extents, Work::Rewrite)))
        });
        let unmeasured = self.extents().filter(|extent| extent.effect.work == Work::Build).map(|extent| extent.effect.relation.clone()).collect();
        Space { needed_bytes, unmeasured }
    }

    #[must_use]
    pub fn review(&self) -> Review { Review::Changes { is_new: self.is_new, steps: Box::new(self.steps.clone()), effects: self.extents().map(|extent| extent.effect.clone()).collect() } }

    pub(super) fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.database), reason) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Review {
    Files,
    Changes { is_new: bool, steps: Box<Steps>, effects: Vec<Effect> },
}

// --- [APPROVALS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub lock_timeout: Duration = LOCK_TIMEOUT,
    pub patience: Duration = Duration::from_mins(1),
    pub standstill: Duration = Duration::from_mins(10),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Environment {
    pub(crate) reserved: Vec<String>,
    pub(crate) partitions: BTreeMap<QualifiedName, Partitioning>,
    pub(crate) inputs: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) owner: String,
    pub(crate) limits: Limits,
    pub(crate) environment: Environment,
    pub(crate) observed: String,
    pub(crate) start: State,
    pub(crate) outcome: Catalog,
    pub(crate) version: Version,
    pub(crate) declared: BTreeSet<Id>,
    pub(crate) adopted: BTreeSet<Id>,
    pub(crate) needed_versions: BTreeSet<String>,
    pub(crate) former_versions: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    pub(super) proposal: Proposal,
    pub(crate) run: Run,
}

impl Deref for Approved {
    type Target = Proposal;

    fn deref(&self) -> &Proposal { &self.proposal }
}

impl Approved {
    #[must_use]
    pub const fn adopted(&self) -> &BTreeSet<Id> { &self.run.adopted }

    #[must_use]
    pub fn has_changes(&self) -> bool { !self.run.start.records.versions.contains_key(&self.version) || self.statements().next().is_some() }

    fn position(&self, state: &State) -> Result<usize, PostgresError> {
        let Run { observed, start, .. } = &self.run;
        let is_recorded = state.records.versions == start.records.versions && state.records.excluded == start.records.excluded;
        let (start, stage) = (start.stage(), state.stage());
        let position = chain!([observed, &start], self.rehearsal.iter().map(|step| &step.reached)).position(|reached| *reached == stage);
        position.filter(|_| is_recorded).ok_or_else(|| self.refused("changed after its schema was compared with the declared one"))
    }

    fn remaining(&self, position: usize, live: &Catalog) -> impl Iterator<Item = (&Step, Budget)> {
        let is_blocking = |step: &RehearsedStep| step.extents.iter().any(|extent| extent.effect.blocks != Blocks::Nothing);
        let invalid = live.unusable_indexes().cloned().collect::<BTreeSet<_>>();
        let is_due = move |place: usize, step: &Step| place + 1 >= position || matches!(step, Step::IndexRemoval { index, .. } if invalid.contains(index));
        let steps = iter::zip(self.steps.iter(), &self.rehearsal).enumerate().filter(move |(place, (step, _))| is_due(*place, step));
        steps.map(move |(_, (step, rehearsed))| match Budget::from(step) {
            Budget::Whole if !is_blocking(rehearsed) => (step, Budget::Waits),
            budget => (step, budget),
        })
    }
}

#[cfg(not(feature = "docker"))]
impl Environment {
    async fn observe(&self, connection: &mut PgConnection) -> Result<(State, String), PostgresError> {
        let reserved = self.reserved.iter().map(String::as_str).collect_vec();
        let tables = self.partitions.keys().map(QualifiedName::sql).collect_vec();
        let partitioned = tables.iter().map(String::as_str).collect_vec();
        let state = State::read(connection, &Scope { reserved: &reserved, partitioned: &partitioned, .. }).await?;
        let basis = digest([self.inputs.clone(), state.catalog.digest()]);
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
        let identity =
            async |connection: &mut PgConnection| sqlx::query_as::<_, (i32, String, String)>("SELECT pg_backend_pid(), current_user::text, current_database()::text").fetch_one(connection).await;
        let ((backend, role, database), (other, ..)) = (identity(&mut *owner).await?, identity(&mut *companion).await?);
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

    pub async fn run(&mut self, steps: impl IntoIterator<Item = &Step>) -> Result<(), PostgresError> { self.perform(steps.into_iter().map(|step| (step, Budget::from(step)))).await }

    pub(crate) async fn settle(
        mut self,
        approved: &Approved,
        preparation: Option<&Step>,
        read: impl AsyncFn(&mut PgConnection) -> Result<(State, String), PostgresError>,
    ) -> Result<(), PostgresError> {
        let (state, basis) = read(&mut *self.companion).await?;
        let planned = approved.run.start.records.versions.get(&approved.version);
        let is_done = state.settled(&approved.version, &basis, &approved.run.needed_versions).is_some_and(|recorded| preparation.is_none() || planned != Some(recorded));
        if !is_done {
            let position = approved.position(&state)?;
            let preparing = preparation.filter(|_| position == 0).map(|step| (step, Budget::Waits));
            self.perform(preparing).await?;
            installation::reconcile(self.owner.as_mut(), &SCHEMA).await?;
            self.perform(approved.remaining(position, &state.catalog)).await?;
            let (State { catalog, .. }, basis) = read(&mut *self.companion).await?;
            self.record(approved, &catalog, basis).await?;
        }
        self.add_partitions(&approved.run.environment.partitions).await
    }

    async fn record(&mut self, approved: &Approved, catalog: &Catalog, basis: String) -> Result<(), PostgresError> {
        let Run { outcome, version, declared, adopted, needed_versions, former_versions, .. } = &approved.run;
        let left = catalog.changes(outcome, &Retention { .. }).map_err(|conflict| approved.refused(conflict))?;
        left.is_empty().ok_or_else(|| approved.refused(format_args!("still differs from its declared schema: {left}")))?;
        let mut transaction = self.owner.as_mut().begin().await?;
        execute(&mut transaction, "SET LOCAL synchronous_commit TO DEFAULT".to_owned()).await?;
        Records::exclude(&mut transaction, adopted).await?;
        Records::settle(&mut transaction, &approved.version, &Version { basis, ..version.clone() }, declared, needed_versions, former_versions).await?;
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
        match step {
            Step::Alone { statement, .. } | Step::IndexRemoval { statement, .. } => self.persist(async |session| session.send(slice::from_ref(statement), budget, report).await).await,
            Step::Transaction { statements, .. } | Step::Build { statements, .. } => self.persist(async |session| session.send(statements, budget, report).await).await,
            Step::ConcurrentIndex { create, discard_invalid, .. } => {
                let building = async |session: &mut Self| {
                    session.send(slice::from_ref(discard_invalid), budget, report).await?;
                    session.send(slice::from_ref(create), budget, report).await
                };
                match self.persist(building).await {
                    Err(failure) => PostgresError::cleaned(Err(failure), self.persist(async |session| session.send(slice::from_ref(discard_invalid), budget, report).await).await),
                    built => built,
                }
            }
            Step::Backfill { relation, columns } => {
                let Self { companion, database, limits, .. } = self;
                match Backfill::new(relation, columns, limits.lock_timeout).run(companion, limits.standstill, |batch| report(Event::Batch(batch))).await {
                    Ok(Outcome::Complete) => Ok(()),
                    Ok(Outcome::Unfinished(obstruction)) => Err(PostgresError::Filling { database: database.clone(), relation: relation.clone(), obstruction }),
                    Err(failure) => Err(failed_statement(database, step, failure, Vec::new())),
                }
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
            for partition in table.missing() {
                self.persist(async |session| partition.create(session.owner.as_mut(), session.limits.lock_timeout).await.map_err(Halt::from)).await?;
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

impl From<&Step> for Budget {
    fn from(step: &Step) -> Self {
        match step {
            Step::Alone { .. } | Step::IndexRemoval { .. } | Step::ConcurrentIndex { .. } | Step::Backfill { .. } => Self::Alone,
            Step::Build { .. } => Self::Unlimited,
            Step::Transaction { work: Work::Definition, .. } => Self::Whole,
            Step::Transaction { work: Work::Scan | Work::Build | Work::Rewrite | Work::Backfill, .. } => Self::Waits,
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
    pub(crate) async fn settle_schema(&self, approved: &Approved, preparation: Option<&Step>, password: &SecretString, report: &(dyn Fn(Progress<'_>) + Sync)) -> Result<(), PostgresError> {
        let Run { owner, limits, environment, .. } = &approved.run;
        let options = self.login(owner, password, &approved.database).maintenance_options(Duration::ZERO)?.options(RUN_SETTINGS.iter().copied()).extra_float_digits(None);
        let settling = self.with_cluster(&approved.database, None, async |companion| {
            let running = self.with_options(options, async |connection| {
                let opened = Session::open(connection, companion, *limits, report).await;
                let session = opened.map_err(|failure| failure.with_remaining_steps(approved.steps.iter()))?;
                session.settle(approved, preparation, async |connection| environment.observe(connection).await).await
            });
            running.await
        });
        settling.await
    }

    pub async fn schema_compatibility(&self, database: &str, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, PostgresError> {
        let scope = Scope { reserved: self.reserved_schemas, .. };
        self.with_cluster(database, None, async |connection| Ok(State::read(connection, &scope).await?.compatibility(versions))).await
    }
}

pub(crate) async fn change(connection: &mut PgConnection, database: &str, statement: &str) -> Result<(), PostgresError> {
    execute(connection, statement.to_owned()).await.map_err(|source| failed_statement(database, statement, source.into(), Vec::new()))
}
