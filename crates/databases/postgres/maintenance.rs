use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use bytesize::ByteSize;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx::{FromRow, PgConnection};
use tokio::time::sleep;

use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::installation::{Fraction, LOCK_TIMEOUT, QualifiedName};
use crate::ownership::database_owner;
use crate::partitions::{Partitioning, Refusal, Table};
use crate::replication::{Lsn, is_followed};
use crate::roles::assume;
use crate::schema::backfill::Backfill;
use crate::schema::execution::change;
use crate::schema::installation::SchemaObjects;
use crate::schema::versions::{LOCK, Records, SCHEMA};
use crate::server::{Server, execute, execute_formatted, milliseconds, poll};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POLICY]

#[derive(Debug, Clone, Copy)]
pub struct Policy<'policy> {
    pub partitions: &'policy BTreeMap<QualifiedName, Partitioning> = const { &BTreeMap::new() },
    pub repacking: Option<Repacking> = None,
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

#[derive(Debug, Clone, Copy)]
pub struct Repacking {
    pub unused_space: Fraction,
    pub free_bytes: Option<u64> = None,
}

// --- [REPORT]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase")]
#[display(rename_all = "kebab-case")]
pub enum Action {
    Create,
    Fill,
    Detach,
    Retain,
    Refresh,
    Drop,
    Analyze,
    Vacuum,
    #[display("repack")]
    Repack {
        unused_bytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{action} {relation}")]
pub struct Step {
    pub action: Action,
    pub relation: QualifiedName,
}

#[derive(Debug, Default)]
pub struct Report {
    pub done: Vec<Step>,
    pub left: Vec<Remainder>,
}

#[derive(Debug, thiserror::Error)]
pub enum Remainder {
    #[error("gave way to a change or a copy of the database")]
    Locked,
    #[error("did nothing, as this server is a standby and follows its writer")]
    Standby,
    #[error("was not asked to {step} yet")]
    Postponed { step: Step },
    #[error("could not {step}")]
    Failed { step: Step, source: PostgresError },
    #[error("did not {step}, {obstacle}")]
    Obstructed { step: Step, obstacle: Obstacle },
    #[error("table {table} {refusal}")]
    UnfitTable { table: QualifiedName, refusal: Refusal },
    #[error("could not measure the unused space of tables")]
    UnmeasuredSpace(#[source] PostgresError),
}

impl Remainder {
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Locked | Self::Standby | Self::Postponed { .. } => true,
            Self::Obstructed { obstacle, .. } => matches!(obstacle, Obstacle::OpenBackfill | Obstacle::InvalidIndex { is_building: true, .. }),
            Self::Failed { source, .. } | Self::UnmeasuredSpace(source) => source.is_transient(),
            Self::UnfitTable { .. } => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "snake_case")]
pub enum Obstacle {
    #[display("as no unique index over plain columns identifies its rows, without which its readers would be blocked")]
    MissingIndex,
    #[display("as its index {index} {}", if *is_building { "is still being built" } else { "is invalid. Drop or reindex it" })]
    InvalidIndex { index: String, is_building: bool },
    #[display("as some of its rows are still being filled")]
    OpenBackfill,
    #[display("which needs {} of disk, where {} is free", ByteSize(*needed_bytes), free_bytes.map_or_else(|| "an unknown size".to_owned(), |free| ByteSize(free).to_string()))]
    InsufficientDisk { needed_bytes: u64, free_bytes: Option<u64> },
    #[display("which exceeds its threshold {times} times and waits for autovacuum")]
    Autovacuum { times: u64 },
}

// --- [TURNS]

#[derive(derive_more::From)]
enum Halt {
    Locked,
    #[from(PostgresError, sqlx::Error)]
    Failed(PostgresError),
}

#[derive(Debug, Deserialize)]
pub(crate) struct Work {
    #[serde(flatten)]
    step: Step,
    statements: Vec<String>,
    needs: Vec<QualifiedName> = Vec::new(),
    obstacle: Option<Obstacle> = None,
    needed_bytes: Option<u64> = None,
}

struct Turn<'turn, Proceed> {
    server: &'turn Server<'turn>,
    database: &'turn str,
    owner: String,
    backend: i32,
    policy: &'turn Policy<'turn>,
    proceed: Proceed,
    report: Report,
}

impl<Proceed: AsyncFn(&Step, &Report) -> bool> Turn<'_, Proceed> {
    async fn perform(&mut self, session: &mut PgConnection, works: impl IntoIterator<Item = Work>) -> Result<(), Halt> {
        let mut unmet = BTreeSet::new();
        for Work { step, statements, needs, obstacle, needed_bytes } in works {
            let relation = step.relation.clone();
            let is_done = match obstacle.or(self.shortage(needed_bytes).await?) {
                Some(obstacle) => {
                    self.report.left.push(Remainder::Obstructed { step, obstacle });
                    false
                }
                None if needs.iter().any(|need| unmet.contains(need)) => false,
                None => {
                    let within = needed_bytes.map(|_| self.policy.lock_timeout);
                    self.attempt(&mut *session, step, async |connection| run(connection, statements, within).await).await?
                }
            };
            (!is_done).then(|| unmet.insert(relation));
        }
        Ok(())
    }

    async fn attempt(&mut self, session: &mut PgConnection, step: Step, work: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<bool, Halt> {
        self.require_lock(&mut *session).await?;
        if !(self.proceed)(&step, &self.report).await {
            self.report.left.push(Remainder::Postponed { step });
            return Ok(false);
        }
        let worked = tokio::select! {
            biased;
            worked = work(&mut *session) => worked,
            never = self.server.give_way(self.database, self.backend) => never,
        };
        let Err(source) = worked else {
            self.report.done.push(step);
            return Ok(true);
        };
        self.require_lock(session).await?;
        self.report.left.push(Remainder::Failed { step, source });
        Ok(false)
    }

    async fn require_lock(&self, session: &mut PgConnection) -> Result<(), Halt> { (!is_awaited(session, self.backend).await?).ok_or(Halt::Locked) }

    async fn shortage(&self, needed_bytes: Option<u64>) -> Result<Option<Obstacle>, PostgresError> {
        let Some(needed_bytes) = needed_bytes else { return Ok(None) };
        let free_bytes = match self.policy.repacking.and_then(|repacking| repacking.free_bytes) {
            None => self.server.free_bytes().await?,
            stated => stated,
        };
        Ok(free_bytes.is_none_or(|free| free < needed_bytes).then_some(Obstacle::InsufficientDisk { needed_bytes, free_bytes }))
    }

    // --- [PARTITIONS]

    async fn create_partitions(&mut self, session: &mut PgConnection) -> Result<(), Halt> {
        let Policy { partitions, lock_timeout, .. } = *self.policy;
        let mut tables = Vec::with_capacity(partitions.len());
        for (name, partitioning) in partitions {
            let read = Table::read(&mut *session, name, partitioning).await?;
            let refusal = read.as_ref().map_or_else(|refusal| Some(refusal.clone()), |table| table.excess.clone());
            self.report.left.extend(refusal.map(|refusal| Remainder::UnfitTable { table: name.clone(), refusal }));
            tables.extend(read);
        }
        let creations = tables.iter().flat_map(|table| table.missing.iter().map(|missing| (missing.name.clone(), table.creation(missing, lock_timeout))));
        self.perform(session, creations.map(|(relation, creation)| Work { step: Step { action: Action::Create, relation }, statements: vec![creation], .. })).await
    }

    // --- [BACKFILLS]

    async fn fill_columns(&mut self, connection: &mut PgConnection) -> Result<(), Halt> {
        const STANDSTILL: Duration = Duration::from_mins(1);
        let Records { renames, .. } = Records::read(&mut *connection).await?;
        let open = renames.iter().map(|(path, renamed)| (path, renamed.open_fills())).filter(|(_, fills)| !fills.is_empty()).collect_vec();
        if open.is_empty() {
            return Ok(());
        }
        let Either::Left(mut guard) = LOCK.try_acquire(connection).await? else { return Err(Halt::Locked) };
        let session = guard.as_mut();
        execute_formatted(&mut *session, sqlx::query_scalar(include_str!("schema/formats.sql")).bind(&self.owner)).await?;
        for (path, fills) in &open {
            let mut backfill = Backfill::new(path, fills, self.policy.lock_timeout);
            let begun = backfill.advance(&mut *session).await?;
            let Some(relation) = QualifiedName::from_sql(path).filter(|_| begun.is_some()) else { continue };
            let filling = async |connection: &mut PgConnection| backfill.run(connection, STANDSTILL, |_| ()).await;
            self.attempt(&mut *session, Step { action: Action::Fill, relation }, filling).await?;
        }
        Ok(())
    }
}

// --- [INDEXES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OutdatedIndex {
    pub name: String,
    pub extensions: Vec<String>,
    #[sqlx(try_from = "i64")]
    pub bytes: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [MAINTENANCE]

    pub async fn maintain(&self, database: &str, policy: &Policy<'_>, proceed: impl AsyncFn(&Step, &Report) -> bool) -> Result<Report, PostgresError> {
        let maintaining = self.turn(database, policy, proceed, async |turn, connection| {
            turn.create_partitions(&mut *connection).await?;
            let Either::Left(mut guard) = LOCK.try_acquire(connection).await? else { return Err(Halt::Locked) };
            let session = guard.as_mut();
            for (name, partitioning) in policy.partitions {
                let retirement = Table::read(&mut *session, name, partitioning).await?.map_or_default(|table| table.retirement);
                turn.perform(&mut *session, retirement).await?;
            }
            let due = sqlx::query_scalar::<_, Json<Work>>(include_str!("maintenance/due.sql")).bind(Json(policy.partitions.iter().collect_vec())).fetch_all(&mut *session).await?;
            turn.perform(&mut *session, due.into_iter().map(|Json(work)| work)).await?;
            let Some(Repacking { unused_space, .. }) = policy.repacking else { return Ok(()) };
            match unused_tables(&mut *session, &turn.owner, unused_space).await {
                Ok(measured) => turn.perform(session, measured.into_iter().map(|Json(work)| work)).await?,
                Err(source) => turn.report.left.push(Remainder::UnmeasuredSpace(source)),
            }
            Ok(())
        });
        maintaining.await
    }

    pub async fn advance(&self, database: &str, policy: &Policy<'_>, proceed: impl AsyncFn(&Step, &Report) -> bool) -> Result<Report, PostgresError> {
        let advancing = self.turn(database, policy, proceed, async |turn, connection| {
            turn.create_partitions(&mut *connection).await?;
            turn.fill_columns(connection).await
        });
        advancing.await
    }

    async fn turn<Proceed: AsyncFn(&Step, &Report) -> bool>(
        &self,
        database: &str,
        policy: &Policy<'_>,
        proceed: Proceed,
        take: impl AsyncFnOnce(&mut Turn<'_, Proceed>, &mut PgConnection) -> Result<(), Halt>,
    ) -> Result<Report, PostgresError> {
        let taking = self.with_owner(database, policy.lock_timeout, async |connection, owner| {
            let (backend, is_standby) = sqlx::query_as::<_, (i32, bool)>("SELECT pg_backend_pid(), pg_is_in_recovery()").fetch_one(&mut *connection).await?;
            if is_standby {
                return Ok(Report { left: vec![Remainder::Standby], ..Report::default() });
            }
            let mut turn = Turn { server: self, database, owner, backend, policy, proceed, report: Report::default() };
            match take(&mut turn, connection).await {
                Err(Halt::Failed(failure)) => return Err(failure),
                Err(Halt::Locked) => turn.report.left.push(Remainder::Locked),
                Ok(()) => (),
            }
            Ok(turn.report)
        });
        Box::pin(taking).await
    }

    async fn with_owner<T>(&self, database: &str, lock_timeout: Duration, run: impl AsyncFnOnce(&mut PgConnection, String) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |connection: &mut PgConnection| {
            let owner = database_owner(&mut *connection).await?;
            assume(&mut *connection, &[&owner]).await?;
            execute(&mut *connection, format!("SET lock_timeout = {}", milliseconds(lock_timeout))).await?;
            run(connection, owner).await
        };
        self.with_cluster(database, session).await
    }

    async fn give_way(&self, database: &str, backend: i32) -> ! {
        const PAUSE: Duration = Duration::from_secs(1);
        loop {
            sleep(PAUSE).await;
            let watching = self.with_cluster(database, async |connection| {
                while !is_awaited(&mut *connection, backend).await? {
                    sleep(PAUSE).await;
                }
                Ok(sqlx::query("SELECT pg_cancel_backend($1)").bind(backend).execute(connection).await.map(drop)?)
            });
            drop(watching.await);
        }
    }

    pub(crate) async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> {
        cfg_select! {
            feature = "docker" => match self.container {
                Some(container) => container.free_bytes().await,
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    // --- [REQUESTS]

    pub async fn repack(&self, database: &str, table: &str, index: Option<&str>, lock_timeout: Duration) -> Result<(), PostgresError> {
        let repacking = self.with_owner(database, lock_timeout, async |connection, _| {
            for statement in sqlx::query_scalar::<_, String>(include_str!("maintenance/repack.sql")).bind(table).bind(index).fetch_all(&mut *connection).await? {
                change(connection, database, &statement).await?;
            }
            Ok(())
        });
        repacking.await
    }

    pub async fn outdated_indexes(&self, database: &str, updates: &[ExtensionChange]) -> Result<Vec<OutdatedIndex>, PostgresError> {
        const INDEXES: &str = concat!(
            include_str!("maintenance/extension_indexes.sql"),
            "select index::regclass::text as name, array_agg(name order by name) as extensions, bytes from dependent
             group by index, bytes having bool_or(is_outdated or name = any($2)) order by bytes desc, name"
        );
        let updated = updates.iter().filter(|update| update.installed.is_some()).map(|update| update.name.as_str()).collect_vec();
        self.with_cluster(database, async |connection| Ok(sqlx::query_as(INDEXES).bind(self.owner).bind(updated).fetch_all(connection).await?)).await
    }

    pub async fn rebuild_indexes(&self, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
        let rebuilding = self.with_owner(database, LOCK_TIMEOUT, async |connection, _| {
            self.record_builds(&mut *connection).await?;
            rebuild(connection, database, indexes).await
        });
        rebuilding.await
    }

    pub(crate) async fn record_builds(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
        const BUILDS: &str = concat!(
            include_str!("maintenance/extension_indexes.sql"),
            "select format('COMMENT ON DATABASE %I IS %L', current_database(), mark || jsonb_build_object('extensions', builds)) from database cross join (
                select jsonb_object_agg(oid, jsonb_build_object('version', extversion, 'outdated_files',
                    array(select file from dependent where dependent.extension = oid and is_outdated order by file))) from pg_extension
             ) recorded(builds) where coalesce(mark ->> 'owner', $1) = $1 and mark -> 'extensions' is distinct from builds"
        );
        execute_formatted(connection, sqlx::query_scalar(BUILDS).bind(self.owner)).await
    }
}

async fn run(connection: &mut PgConnection, statements: Vec<String>, followed_within: Option<Duration>) -> Result<(), PostgresError> {
    if let Some(within) = followed_within {
        let Text(position) = sqlx::query_scalar::<_, Text<Lsn>>("SELECT pg_current_wal_lsn()::text").fetch_one(&mut *connection).await?;
        let followed = poll(within, async || Ok(is_followed(&mut *connection, position).await?.ok_or(()))).await?;
        followed.map_err(|_pending| io::Error::new(ErrorKind::ResourceBusy, "standbys or the archive have not received the changes before it"))?;
    }
    for statement in statements {
        execute(connection, statement).await?;
    }
    Ok(())
}

async fn is_awaited(connection: &mut PgConnection, backend: i32) -> Result<bool, sqlx::Error> {
    const AWAITED: &str = "
        SELECT EXISTS (SELECT FROM pg_catalog.pg_locks held JOIN pg_catalog.pg_locks awaited USING (locktype, database, classid, objid, objsubid)
            WHERE held.pid = $1 AND held.locktype = 'advisory' AND held.granted AND NOT awaited.granted)";
    sqlx::query_scalar(AWAITED).bind(backend).fetch_one(connection).await
}

async fn unused_tables(connection: &mut PgConnection, owner: &str, allowed: Fraction) -> Result<Vec<Json<Work>>, PostgresError> {
    const LOCATING: &str = "
        SELECT set_config('search_path', format('pg_catalog, %I, pg_temp', nspname), false) FROM pg_catalog.pg_extension JOIN pg_catalog.pg_namespace n ON n.oid = extnamespace
        WHERE extname = 'pgstattuple'";
    SchemaObjects { owner: Some(owner), ..SCHEMA }.reconcile(&mut *connection).await?;
    execute(&mut *connection, format!("CREATE EXTENSION IF NOT EXISTS pgstattuple SCHEMA {}", SCHEMA.name)).await?;
    sqlx::query(LOCATING).execute(&mut *connection).await?;
    Ok(sqlx::query_scalar(include_str!("maintenance/unused_space.sql")).bind(f64::from(allowed)).fetch_all(connection).await?)
}

pub(crate) async fn refresh_collations(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let outdated = sqlx::query_as::<_, (Vec<String>, String)>(include_str!("maintenance/collations.sql")).fetch_one(&mut *connection);
    let (indexes, refresh) = outdated.await?;
    rebuild(connection, database, &indexes).await?;
    Ok(execute(connection, refresh).await?)
}

async fn rebuild(connection: &mut PgConnection, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
    for statement in sqlx::query_scalar::<_, String>(include_str!("maintenance/rebuild.sql")).bind(indexes).fetch_all(&mut *connection).await? {
        change(connection, database, &statement).await?;
    }
    Ok(())
}
