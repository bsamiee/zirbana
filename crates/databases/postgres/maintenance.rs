use core::time::Duration;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use bytesize::ByteSize;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgArguments;
use sqlx::types::{Json, Text};
use sqlx::{PgConnection, Postgres, query::QueryScalar};
use tokio::time::sleep;

use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::installation::{Fraction, LOCK_TIMEOUT, QualifiedName};
use crate::partitions::{Partitioning, Refusal, Table};
use crate::replication::{Lsn, is_followed};
use crate::roles::assume_owner;
use crate::schema::backfill::Backfill;
use crate::schema::execution::change;
use crate::schema::installation::SchemaObjects;
use crate::schema::versions::{LOCK, Records, SCHEMA};
use crate::server::{Server, execute, execute_formatted, milliseconds, poll};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POLICIES]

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

// --- [REPORTS]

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OutdatedIndex {
    pub name: String,
    pub extensions: Vec<String>,
    pub bytes: u64,
}

#[derive(Deserialize)]
struct DependentIndexes {
    outdated: Vec<OutdatedIndex>,
    recording: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[display(
    "{} ({}), built before an update of {}. This leaves {}",
    indexes.iter().map(|index| &index.name).format(", "),
    ByteSize(indexes.iter().map(|index| index.bytes).sum()),
    indexes.iter().flat_map(|index| &index.extensions).unique().format(", "),
    uncovered.iter().format(", and ")
)]
pub struct OutdatedIndexes {
    pub indexes: Vec<OutdatedIndex>,
    pub uncovered: Vec<Cow<'static, str>>,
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
        for Work { step, statements, needs, obstacle, needed_bytes } in works {
            match obstacle.or(self.shortage(needed_bytes).await?) {
                Some(obstacle) => self.report.left.push(Remainder::Obstructed { step, obstacle }),
                None if needs.iter().all(|need| self.report.done.iter().any(|done| done.relation == *need)) => {
                    let within = needed_bytes.map(|_| self.policy.lock_timeout);
                    self.attempt(&mut *session, step, async |connection| run(connection, statements, within).await).await?;
                }
                None => (),
            }
        }
        Ok(())
    }

    async fn attempt(&mut self, session: &mut PgConnection, step: Step, work: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<(), Halt> {
        self.require_lock(&mut *session).await?;
        if !(self.proceed)(&step, &self.report).await {
            self.report.left.push(Remainder::Postponed { step });
            return Ok(());
        }
        let worked = tokio::select! {
            biased;
            worked = work(&mut *session) => worked,
            never = self.server.give_way(self.database, self.backend) => never,
        };
        match worked {
            Ok(()) => self.report.done.push(step),
            Err(source) => {
                self.require_lock(session).await?;
                self.report.left.push(Remainder::Failed { step, source });
            }
        }
        Ok(())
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn maintain(&self, database: &str, policy: &Policy<'_>, proceed: impl AsyncFn(&Step, &Report) -> bool) -> Result<Report, PostgresError> {
        let maintaining = self.turn(database, policy, proceed, async |turn, session| {
            for (name, partitioning) in policy.partitions {
                let retirement = Table::read(&mut *session, name, partitioning).await?.map_or_default(|table| table.retirement);
                turn.perform(&mut *session, retirement).await?;
            }
            execute(&mut *session, "SET search_path = ''".to_owned()).await?;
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
        const STANDSTILL: Duration = Duration::from_mins(1);
        let advancing = self.turn(database, policy, proceed, async |turn, session| {
            let Records { renames, .. } = Records::read(&mut *session).await?;
            for (path, renamed) in &renames {
                let fills = renamed.open_fills();
                let mut backfill = Backfill::new(path, &fills, policy.lock_timeout);
                let pending = backfill.pending(&mut *session).await?;
                let Some(relation) = QualifiedName::try_from(path.clone()).ok().filter(|_| pending.is_some()) else { continue };
                execute_formatted(&mut *session, sqlx::query_scalar(include_str!("schema/formats.sql")).bind(&turn.owner)).await?;
                let filling = async |connection: &mut PgConnection| backfill.run(connection, STANDSTILL, |_| ()).await;
                turn.attempt(&mut *session, Step { action: Action::Fill, relation }, filling).await?;
            }
            Ok(())
        });
        advancing.await
    }

    pub async fn repack(&self, database: &str, table: &str, index: Option<&str>, lock_timeout: Duration) -> Result<(), PostgresError> {
        let statements = sqlx::query_scalar::<Postgres, String>(include_str!("maintenance/repack.sql")).bind(table).bind(index);
        self.with_owner(database, lock_timeout, async |connection, _| change_each(connection, database, statements).await).await
    }

    pub async fn outdated_indexes(&self, database: &str, updates: &[ExtensionChange]) -> Result<Option<OutdatedIndexes>, PostgresError> {
        const GEOGRAPHIES: &str = "stored lines and areas with a vertex at ±180° or a pole, which need `UPDATE t SET g = g::geometry::geography` before the rebuild";
        const COMPUTED_VALUES: &str = "generated columns and materialized views, which can hold values from before the update and appear in no list of indexes";
        let updated = updates.iter().filter(|update| update.installed.is_some()).map(|update| update.name.as_str()).collect_vec();
        let DependentIndexes { outdated: indexes, .. } = self.with_cluster(database, async |connection| Ok(self.dependent_indexes(connection, &updated).await?)).await?;
        let is_spatial = indexes.iter().flat_map(|index| &index.extensions).any(|name| name == "postgis");
        let uncovered = is_spatial.then_some(GEOGRAPHIES).into_iter().chain([COMPUTED_VALUES]).map(Cow::Borrowed).collect();
        Ok((!indexes.is_empty()).then_some(OutdatedIndexes { indexes, uncovered }))
    }

    pub async fn rebuild_indexes(&self, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
        let rebuilding = self.with_owner(database, LOCK_TIMEOUT, async |connection, _| {
            self.record_builds(&mut *connection).await?;
            rebuild(connection, database, indexes).await
        });
        rebuilding.await
    }

    pub(crate) async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> {
        cfg_select! {
            feature = "docker" => match self.administrator.container {
                Some(container) => container.free_bytes().await,
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    pub(crate) async fn record_builds(&self, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
        let DependentIndexes { recording, .. } = self.dependent_indexes(&mut *connection, &[]).await?;
        execute(connection, recording.unwrap_or_default()).await
    }

    async fn dependent_indexes(&self, connection: &mut PgConnection, updated: &[&str]) -> Result<DependentIndexes, sqlx::Error> {
        let reading = sqlx::query_scalar(include_str!("maintenance/extension_indexes.sql")).bind(self.owner).bind(updated);
        reading.fetch_one(connection).await.map(|Json(indexes)| indexes)
    }

    async fn turn<Proceed: AsyncFn(&Step, &Report) -> bool>(
        &self,
        database: &str,
        policy: &Policy<'_>,
        proceed: Proceed,
        work: impl AsyncFnOnce(&mut Turn<'_, Proceed>, &mut PgConnection) -> Result<(), Halt>,
    ) -> Result<Report, PostgresError> {
        let taking = self.with_owner(database, policy.lock_timeout, async |connection, owner| {
            let (backend, is_standby) = sqlx::query_as::<_, (i32, bool)>("SELECT pg_backend_pid(), pg_is_in_recovery()").fetch_one(&mut *connection).await?;
            if is_standby {
                return Ok(Report { left: vec![Remainder::Standby], ..Report::default() });
            }
            let mut turn = Turn { server: self, database, owner, backend, policy, proceed, report: Report::default() };
            let working = async {
                turn.create_partitions(&mut *connection).await?;
                let Either::Left(mut guard) = LOCK.try_acquire(connection).await? else { return Err(Halt::Locked) };
                work(&mut turn, guard.as_mut()).await
            };
            match working.await {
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
            let owner = assume_owner(&mut *connection, &[]).await?;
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
}

pub(crate) async fn refresh_collations(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let outdated = sqlx::query_as::<_, (Vec<String>, String)>(include_str!("maintenance/collations.sql")).fetch_one(&mut *connection);
    let (indexes, refresh) = outdated.await?;
    rebuild(connection, database, &indexes).await?;
    Ok(execute(connection, refresh).await?)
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

async fn rebuild(connection: &mut PgConnection, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
    change_each(connection, database, sqlx::query_scalar(include_str!("maintenance/rebuild.sql")).bind(indexes)).await
}

async fn change_each(connection: &mut PgConnection, database: &str, statements: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), PostgresError> {
    for statement in statements.fetch_all(&mut *connection).await? {
        change(connection, database, &statement).await?;
    }
    Ok(())
}
