use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use bytesize::ByteSize;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx::{Connection, FromRow, PgConnection, postgres::types::Oid};
use tokio::time::sleep;

use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::installation::{Fraction, LOCK_TIMEOUT, QualifiedName};
use crate::ownership::{OwnershipComment, database_owner};
use crate::partitions::{Partitioning, Refusal, Retirement, Table, drop_retired};
use crate::replication::{Lsn, is_followed};
use crate::schema::backfill::{Backfill, Batch, Outcome};
use crate::schema::execution::change;
use crate::schema::installation::{self, SchemaObjects};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Action {
    #[display("create")]
    Create,
    #[display("fill")]
    Fill,
    #[display("detach")]
    Detach,
    #[display("retain")]
    Retain,
    #[display("refresh")]
    Refresh,
    #[display("drop")]
    Drop,
    #[display("analyze")]
    Analyze,
    #[display("repack")]
    Repack { unused_bytes: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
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
    #[error("did not {step}, as no index identifies its rows, without which its readers would be blocked")]
    MissingIndex { step: Step },
    #[error("did not {step}, as its index {index} {}", if *is_building { "is still being built" } else { "is invalid. Drop or reindex it" })]
    InvalidIndex { step: Step, index: String, is_building: bool },
    #[error("did not {step}, as some of its rows are still being filled")]
    OpenBackfill { step: Step },
    #[error("did not {step}, as standbys or the archive have not received the changes before it")]
    PendingReplication { step: Step },
    #[error("did not {step}, which needs {} of disk, where {} is free", ByteSize(*needed_bytes), free_bytes.map_or_else(|| "an unknown size".to_owned(), |free| ByteSize(free).to_string()))]
    InsufficientDisk { step: Step, needed_bytes: u64, free_bytes: Option<u64> },
    #[error("table {table} {refusal}")]
    UnfitTable { table: QualifiedName, refusal: Refusal },
    #[error("materialized view {view} keeps the rows of partitions that {} drops, as it can only be refreshed beside its readers with a unique index over plain columns", tables.iter().format(" or "))]
    UnidentifiedView { view: QualifiedName, tables: Vec<QualifiedName> },
    #[error("could not measure the unused space of tables")]
    UnmeasuredSpace(#[source] PostgresError),
    #[error("autovacuum does not reach table {}, which exceeds its threshold {:.0} times", _0.table, _0.score)]
    OverdueVacuum(VacuumPriority),
}

impl Remainder {
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Locked | Self::Standby | Self::Postponed { .. } | Self::OpenBackfill { .. } | Self::PendingReplication { .. } => true,
            Self::InvalidIndex { is_building, .. } => *is_building,
            Self::Failed { source, .. } | Self::UnmeasuredSpace(source) => matches!(source.kind(), ErrorKind::HostUnreachable | ErrorKind::ResourceBusy),
            Self::MissingIndex { .. } | Self::InsufficientDisk { .. } | Self::UnfitTable { .. } | Self::UnidentifiedView { .. } | Self::OverdueVacuum(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, FromRow)]
pub struct VacuumPriority {
    pub table: String,
    pub score: f64,
    pub for_wraparound: bool,
    pub needs_vacuum: bool,
    pub needs_analyze: bool,
}

// --- [TURNS]

#[derive(derive_more::From)]
enum Halt {
    Left(Box<Remainder>),
    #[from(PostgresError, sqlx::Error)]
    Failed(PostgresError),
}

impl From<Remainder> for Halt {
    fn from(remainder: Remainder) -> Self { Self::Left(Box::new(remainder)) }
}

#[derive(Deserialize)]
struct MaterializedView {
    name: QualifiedName,
    tables: Vec<QualifiedName>,
    partitions: Vec<QualifiedName>,
    is_identified: bool,
}

impl MaterializedView {
    async fn refresh(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let mut transaction = connection.begin().await?;
        execute(&mut transaction, format!("REFRESH MATERIALIZED VIEW CONCURRENTLY {}", self.name.sql())).await?;
        let recording = sqlx::query_scalar(include_str!("maintenance/refreshed.sql")).bind(Json(&self.name)).bind(Json(&self.partitions));
        execute_formatted(&mut transaction, recording).await?;
        Ok(transaction.commit().await?)
    }
}

#[derive(Deserialize)]
struct UnusedSpace {
    table: QualifiedName,
    unused_bytes: u64,
    needed_bytes: u64,
    obstacle: Option<Obstacle>,
}

impl UnusedSpace {
    async fn measure(connection: &mut PgConnection, allowed: Fraction, reserved_schemas: &[&str]) -> Result<Vec<Self>, PostgresError> {
        const INSTALLING: &str = "SELECT format('CREATE EXTENSION %I SCHEMA %I', name, $1::text) FROM pg_catalog.pg_available_extensions WHERE name = 'pgstattuple' AND installed_version IS NULL";
        const OWNER: &str = "SELECT pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = current_database()";
        const LOCATING: &str = "
            SELECT set_config('search_path', format('pg_catalog, %I, pg_temp', nspname), true) FROM pg_catalog.pg_extension JOIN pg_catalog.pg_namespace n ON n.oid = extnamespace
            WHERE extname = 'pgstattuple'";
        let owner = sqlx::query_scalar::<_, String>(OWNER).fetch_one(&mut *connection).await?;
        installation::reconcile(&mut *connection, &SchemaObjects { owner: Some(&owner), ..SCHEMA }).await?;
        execute_formatted(&mut *connection, sqlx::query_scalar(INSTALLING).bind(SCHEMA.name)).await?;
        let mut transaction = connection.begin().await?;
        let search_path = sqlx::query_scalar::<_, String>(LOCATING).fetch_optional(&mut *transaction).await?;
        search_path.ok_or_else(|| PostgresError::refused("extension `pgstattuple`", "is not available on this server"))?;
        let measuring = sqlx::query_scalar::<_, Json<Self>>(include_str!("maintenance/unused_space.sql")).bind(f64::from(allowed)).bind(reserved_schemas);
        let measured = measuring.fetch_all(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(measured.into_iter().map(|Json(space)| space).collect())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Obstacle {
    MissingIndex,
    OpenBackfill,
    InvalidIndex { index: String, is_building: bool },
}

impl Obstacle {
    fn before(self, step: Step) -> Remainder {
        match self {
            Self::MissingIndex => Remainder::MissingIndex { step },
            Self::OpenBackfill => Remainder::OpenBackfill { step },
            Self::InvalidIndex { index, is_building } => Remainder::InvalidIndex { step, index, is_building },
        }
    }
}

struct Turn<'turn, Proceed> {
    server: &'turn Server<'turn>,
    database: &'turn str,
    backend: i32,
    policy: &'turn Policy<'turn>,
    proceed: Proceed,
    report: Report,
}

impl<'turn, Proceed: AsyncFn(&Step, &Report) -> bool> Turn<'turn, Proceed> {
    async fn run(&mut self, connection: &mut PgConnection) -> Result<(), Halt> {
        let tables = self.create_partitions(&mut *connection).await?;
        let Either::Left(mut guard) = LOCK.try_acquire(connection).await? else { return Err(Remainder::Locked.into()) };
        let session = guard.as_mut();
        self.retire_partitions(&mut *session, &tables).await?;
        self.drop_partitions(&mut *session).await?;
        self.analyze_partitioned_tables(&mut *session).await?;
        if let Some(repacking) = self.policy.repacking {
            self.repack_tables(&mut *session, repacking).await?;
        }
        let overdue = vacuum_priorities(&mut *session, 2).await?;
        self.report.left.extend(overdue.into_iter().map(Remainder::OverdueVacuum));
        Ok(())
    }

    async fn perform(&mut self, session: &mut PgConnection, action: Action, relation: &QualifiedName, work: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<bool, Halt> {
        match self.admit(&mut *session, Step { action, relation: relation.clone() }).await? {
            Some(step) => self.complete(session, step, work).await,
            None => Ok(false),
        }
    }

    async fn admit(&mut self, session: &mut PgConnection, step: Step) -> Result<Option<Step>, Halt> {
        self.require_lock(session).await?;
        if (self.proceed)(&step, &self.report).await {
            return Ok(Some(step));
        }
        self.report.left.push(Remainder::Postponed { step });
        Ok(None)
    }

    async fn complete(&mut self, session: &mut PgConnection, step: Step, work: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<bool, Halt> {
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

    async fn require_lock(&self, session: &mut PgConnection) -> Result<(), Halt> { (!is_awaited(session, self.backend).await?).ok_or_else(|| Remainder::Locked.into()) }

    // --- [BACKFILLS]

    async fn fill_columns(&mut self, connection: &mut PgConnection) -> Result<(), Halt> {
        const STANDSTILL: Duration = Duration::from_mins(1);
        let Records { renames, .. } = Records::read(&mut *connection).await?;
        let open = renames.iter().map(|(path, renamed)| (path, renamed.open_fills())).filter(|(_, fills)| !fills.is_empty()).collect_vec();
        if open.is_empty() {
            return Ok(());
        }
        let Either::Left(mut guard) = LOCK.try_acquire(connection).await? else { return Err(Remainder::Locked.into()) };
        let session = guard.as_mut();
        let owner = database_owner(&mut *session).await?;
        execute_formatted(&mut *session, sqlx::query_scalar(include_str!("schema/formats.sql")).bind(owner)).await?;
        let (database, lock_timeout) = (self.database, self.policy.lock_timeout);
        for (path, fills) in &open {
            let mut backfill = Backfill::new(path, fills, lock_timeout);
            let begun = backfill.advance(&mut *session).await?;
            let Some(table) = QualifiedName::from_sql(path).filter(|_| begun != Batch::Complete) else { continue };
            let filling = async |connection: &mut PgConnection| match backfill.run(connection, STANDSTILL, |_| ()).await? {
                Outcome::Complete => Ok(()),
                Outcome::Unfinished(obstruction) => Err(PostgresError::Filling { database: database.to_owned(), relation: (*path).clone(), obstruction }),
            };
            self.perform(&mut *session, Action::Fill, &table, filling).await?;
        }
        Ok(())
    }

    // --- [PARTITIONS]

    async fn create_partitions(&mut self, session: &mut PgConnection) -> Result<Vec<Table<'turn>>, Halt> {
        let Policy { partitions, lock_timeout, .. } = *self.policy;
        let mut tables = Vec::with_capacity(partitions.len());
        for (name, partitioning) in partitions {
            match Table::read(&mut *session, name, partitioning).await? {
                Ok(table) => {
                    self.report.left.extend(table.excess().map(|refusal| Remainder::UnfitTable { table: name.clone(), refusal }));
                    tables.push(table);
                }
                Err(refusal) => self.report.left.push(Remainder::UnfitTable { table: name.clone(), refusal }),
            }
        }
        for missing in tables.iter().flat_map(Table::missing) {
            self.perform(&mut *session, Action::Create, &missing.name, async |connection| missing.create(connection, lock_timeout).await).await?;
        }
        Ok(tables)
    }

    async fn retire_partitions(&mut self, session: &mut PgConnection, tables: &[Table<'_>]) -> Result<(), Halt> {
        for retention in tables.iter().flat_map(Table::retentions) {
            self.perform(&mut *session, Action::Retain, retention.partition, async |connection| retention.apply(connection).await).await?;
        }
        for table in tables {
            for detachment in table.detachments() {
                if !self.perform(&mut *session, Action::Detach, detachment.partition, async |connection| detachment.apply(connection).await).await? {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn drop_partitions(&mut self, session: &mut PgConnection) -> Result<(), Halt> {
        let retired = Retirement::read_all(&mut *session).await?.into_iter().filter(|retirement| !retirement.is_attached).collect_vec();
        let retiring = self.policy.partitions.iter().filter(|(_, partitioning)| partitioning.retires()).map(|(name, _)| name).collect_vec();
        let views = sqlx::query_scalar::<_, Json<MaterializedView>>(include_str!("maintenance/materialized_views.sql")).bind(Json(retiring)).fetch_all(&mut *session).await?;
        let mut awaited = BTreeSet::new();
        for Json(view) in views {
            if !view.is_identified {
                self.report.left.push(Remainder::UnidentifiedView { view: view.name, tables: view.tables });
            } else if !view.partitions.is_empty() && !self.perform(&mut *session, Action::Refresh, &view.name, async |connection| view.refresh(connection).await).await? {
                awaited.extend(view.partitions);
            }
        }
        for Retirement { partition, .. } in retired.iter().filter(|retirement| !awaited.contains(&retirement.partition)) {
            self.perform(&mut *session, Action::Drop, partition, async |connection| drop_retired(connection, partition).await).await?;
        }
        Ok(())
    }

    // --- [STATISTICS]

    async fn analyze_partitioned_tables(&mut self, session: &mut PgConnection) -> Result<(), Halt> {
        let outdated = sqlx::query_scalar::<_, Json<QualifiedName>>(include_str!("maintenance/partitioned_tables.sql")).fetch_all(&mut *session).await?;
        for Json(table) in outdated {
            let analysis = format!("ANALYZE ONLY {}", table.sql());
            self.perform(&mut *session, Action::Analyze, &table, async |connection| Ok(execute(connection, analysis).await?)).await?;
        }
        Ok(())
    }

    // --- [SPACE]

    async fn repack_tables(&mut self, session: &mut PgConnection, Repacking { unused_space, free_bytes }: Repacking) -> Result<(), Halt> {
        let mut position = written_position(&mut *session).await?;
        let measured = match UnusedSpace::measure(&mut *session, unused_space, self.server.reserved_schemas).await {
            Ok(measured) => measured,
            Err(source) => {
                self.report.left.push(Remainder::UnmeasuredSpace(source));
                return Ok(());
            }
        };
        for UnusedSpace { table, unused_bytes, needed_bytes, obstacle } in measured {
            let repack = format!("REPACK (CONCURRENTLY, ANALYZE) {}", table.sql());
            let step = Step { action: Action::Repack { unused_bytes }, relation: table };
            if let Some(obstacle) = obstacle {
                self.report.left.push(obstacle.before(step));
                continue;
            }
            let free_bytes = match free_bytes {
                Some(stated) => Some(stated),
                None => self.server.free_bytes().await?,
            };
            match free_bytes {
                Some(free) if free >= needed_bytes => {
                    let Some(step) = self.admit(&mut *session, step).await? else { continue };
                    if poll(self.policy.lock_timeout, async || Ok(is_followed(&mut *session, position).await?.ok_or(()))).await?.is_err() {
                        self.report.left.push(Remainder::PendingReplication { step });
                        break;
                    }
                    self.complete(&mut *session, step, async |connection| Ok(execute(connection, repack).await?)).await?;
                    position = written_position(&mut *session).await?;
                }
                free_bytes => self.report.left.push(Remainder::InsufficientDisk { step, needed_bytes, free_bytes }),
            }
        }
        Ok(())
    }
}

// --- [INDEXES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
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
        self.turn(database, policy, proceed, async |turn, connection| turn.run(connection).await).await
    }

    pub async fn create_partitions(&self, database: &str, partitions: &BTreeMap<QualifiedName, Partitioning>, lock_timeout: Duration) -> Result<Report, PostgresError> {
        self.turn(database, &Policy { partitions, lock_timeout, .. }, async |_, _| true, async |turn, connection| turn.create_partitions(connection).await.map(drop)).await
    }

    pub async fn fill_columns(&self, database: &str, lock_timeout: Duration) -> Result<Report, PostgresError> {
        self.turn(database, &Policy { lock_timeout, .. }, async |_, _| true, async |turn, connection| turn.fill_columns(connection).await).await
    }

    async fn turn<Proceed: AsyncFn(&Step, &Report) -> bool>(
        &self,
        database: &str,
        policy: &Policy<'_>,
        proceed: Proceed,
        run: impl AsyncFnOnce(&mut Turn<'_, Proceed>, &mut PgConnection) -> Result<(), Halt>,
    ) -> Result<Report, PostgresError> {
        let maintaining = self.with_cluster(database, None, async |connection| {
            execute(&mut *connection, format!("SET lock_timeout = {}", milliseconds(policy.lock_timeout))).await?;
            let (backend, is_standby) = sqlx::query_as::<_, (i32, bool)>("SELECT pg_backend_pid(), pg_is_in_recovery()").fetch_one(&mut *connection).await?;
            let mut turn = Turn { server: self, database, backend, policy, proceed, report: Report::default() };
            let ran = if is_standby { Err(Remainder::Standby.into()) } else { run(&mut turn, connection).await };
            match ran {
                Ok(()) => Ok(turn.report),
                Err(Halt::Left(remainder)) => Ok(Report { left: turn.report.left.into_iter().chain([*remainder]).collect(), ..turn.report }),
                Err(Halt::Failed(failure)) => Err(failure),
            }
        });
        Box::pin(maintaining).await
    }

    async fn give_way(&self, database: &str, backend: i32) -> ! {
        const PAUSE: Duration = Duration::from_secs(1);
        loop {
            sleep(PAUSE).await;
            let watching = self.with_session(database, async |connection| {
                while !is_awaited(&mut *connection, backend).await? {
                    sleep(PAUSE).await;
                }
                Ok(sqlx::query("SELECT pg_cancel_backend($1)").bind(backend).execute(connection).await.map(drop)?)
            });
            drop(watching.await);
        }
    }

    async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> {
        cfg_select! {
            feature = "docker" => match self.container {
                Some(container) => container.free_bytes().await,
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    // --- [REQUESTS]

    pub async fn vacuum_priorities(&self, database: &str) -> Result<Vec<VacuumPriority>, PostgresError> {
        self.with_cluster(database, None, async |connection| Ok(vacuum_priorities(connection, 0).await?)).await
    }

    pub async fn repack(&self, database: &str, table: &str, index: Option<&str>, lock_timeout: Duration) -> Result<(), PostgresError> {
        let repacking = self.with_cluster(database, None, async |connection| {
            execute(&mut *connection, format!("SET lock_timeout = {}", milliseconds(lock_timeout))).await?;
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
        let listing = self.with_cluster(database, None, async |connection| {
            let (_, mark) = OwnershipComment::read(&mut *connection, database, self.owner).await?;
            Ok(sqlx::query_as(INDEXES).bind(Json(mark.extensions)).bind(updated).fetch_all(connection).await?)
        });
        listing.await
    }

    pub async fn rebuild_indexes(&self, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
        let rebuilding = self.with_cluster(database, None, async |connection| {
            match OwnershipComment::read(&mut *connection, database, self.owner).await? {
                (Claim::Own, _) => record_builds(&mut *connection, (database, self.owner)).await?,
                (Claim::Nobody | Claim::Another, _) => (),
            }
            rebuild(connection, database, indexes).await
        });
        rebuilding.await
    }
}

async fn is_awaited(connection: &mut PgConnection, backend: i32) -> Result<bool, sqlx::Error> {
    const AWAITED: &str = "
        SELECT EXISTS (SELECT FROM pg_catalog.pg_locks held JOIN pg_catalog.pg_locks awaited USING (locktype, database, classid, objid, objsubid)
            WHERE held.pid = $1 AND held.locktype = 'advisory' AND held.granted AND NOT awaited.granted)";
    sqlx::query_scalar(AWAITED).bind(backend).fetch_one(connection).await
}

async fn written_position(connection: &mut PgConnection) -> Result<Lsn, sqlx::Error> {
    let Text(position) = sqlx::query_scalar("SELECT pg_current_wal_lsn()::text").fetch_one(connection).await?;
    Ok(position)
}

async fn vacuum_priorities(connection: &mut PgConnection, missed_rounds: i32) -> Result<Vec<VacuumPriority>, sqlx::Error> {
    const PRIORITIES: &str = "
        SELECT relid::regclass::text AS table, score, for_wraparound, do_vacuum AS needs_vacuum, do_analyze AS needs_analyze
        FROM pg_catalog.pg_stat_autovacuum_scores JOIN pg_catalog.pg_stat_all_tables USING (relid)
        WHERE $1 = 0 OR score >= $1 AND relid NOT IN (SELECT relid FROM pg_catalog.pg_stat_progress_vacuum)
          AND coalesce(greatest(last_vacuum, last_autovacuum, last_analyze, last_autoanalyze) < now() - $1 * current_setting('autovacuum_naptime')::interval, true)
        ORDER BY do_vacuum OR do_analyze DESC, score DESC, 1";
    sqlx::query_as(PRIORITIES).bind(missed_rounds).fetch_all(connection).await
}

pub(crate) async fn record_builds(connection: &mut PgConnection, (database, owner): (&str, &str)) -> Result<(), sqlx::Error> {
    const BUILDS: &str = concat!(
        include_str!("maintenance/extension_indexes.sql"),
        "select coalesce(jsonb_object_agg(oid, jsonb_build_object('version', extversion, 'outdated_files',
            array(select file from dependent where dependent.extension = oid and is_outdated order by file))), '{}') from pg_extension"
    );
    let (_, mark) = OwnershipComment::read(&mut *connection, database, owner).await?;
    let Json(extensions) = sqlx::query_scalar(BUILDS).bind(Json(&mark.extensions)).fetch_one(&mut *connection).await?;
    let recorded = OwnershipComment { extensions, ..mark.clone() };
    if recorded == mark { Ok(()) } else { recorded.write(connection, database).await }
}

pub(crate) async fn refresh_collations(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let outdated = sqlx::query_as::<_, (Vec<String>, String)>(include_str!("maintenance/collations.sql")).fetch_one(&mut *connection);
    let (indexes, refresh) = outdated.await?;
    rebuild(connection, database, &indexes).await?;
    Ok(execute(connection, refresh).await?)
}

async fn rebuild(connection: &mut PgConnection, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
    const TARGETS: &str = "
        SELECT coalesce(tree.relid, named.oid)::oid AS target FROM unnest($1::text[]::regclass[]) named(oid) LEFT JOIN LATERAL pg_partition_tree(named.oid) tree ON tree.isleaf
        LEFT JOIN pg_index i ON i.indexrelid = named.oid GROUP BY target, i.indisexclusion ORDER BY i.indisexclusion IS TRUE DESC, target";
    for target in sqlx::query_scalar::<_, Oid>(TARGETS).bind(indexes).fetch_all(&mut *connection).await? {
        for statement in sqlx::query_scalar::<_, String>(include_str!("maintenance/rebuild.sql")).bind(target).fetch_all(&mut *connection).await? {
            change(connection, database, &statement).await?;
        }
    }
    Ok(())
}
