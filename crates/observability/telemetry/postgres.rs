use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::measurements::{Series, number};
use crate::otlp::unix_nanos;

pub mod pooler;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Postgres {
    pub time: Timestamp,
    pub version: u32,
    pub complete_activity: bool,
    pub max_connections: u64,
    pub clients: u64,
    pub active: u64,
    pub idle_in_transaction: u64,
    pub blocked: u64,
    pub oldest_transaction_ms: Option<u64>,
    pub oldest_statement_ms: Option<u64>,
    pub wait_events: BTreeMap<String, u64>,
    pub lock_waits: BTreeMap<String, LockStatistics>,
    pub oldest_lock_wait: Option<LockWait>,
    pub prepared: PreparedTransactions,
    pub standby: bool,
    pub replicas: u64,
    pub streaming_replicas: u64,
    pub wal_receiver: Option<String>,
    pub inactive_slots: u64,
    pub invalid_slots: u64,
    pub replay_backlog_bytes: Option<u64>,
    pub retained_wal_bytes: Option<u64>,
    pub safe_wal_bytes: Option<u64>,
    pub vacuums: u64,
    pub repacks: u64,
    pub index_builds: u64,
    pub backups: u64,
    pub pending_restart: u64,
    #[serde(default)]
    senders: Vec<Sender>,
    #[serde(default)]
    roles: Vec<RoleActivity>,
    #[serde(default)]
    databases: BTreeMap<String, Database>,
    #[serde(default)]
    wal: Option<Wal>,
    #[serde(default)]
    archives: Option<Archives>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct LockStatistics {
    pub waits: u64,
    pub wait_microseconds: u64,
    pub reset: Option<Timestamp>,
    #[serde(default)]
    pub fastpath_exceeded: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct LockWait {
    pub wait_ms: u64,
    pub blocking_backends: u64,
    pub prepared_blocker: bool,
    pub oldest_blocker_transaction_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct PreparedTransactions {
    pub count: u64,
    pub oldest_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Sender {
    application: String,
    pid: u32,
    state: Option<String>,
    sync_state: Option<String>,
    write_lag_ms: Option<u64>,
    flush_lag_ms: Option<u64>,
    replay_lag_ms: Option<u64>,
    replay_lag_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct RoleActivity {
    database: String,
    username: String,
    clients: u64,
    active: u64,
    idle_in_transaction: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Database {
    commits: u64,
    rollbacks: u64,
    blocks_read: u64,
    blocks_hit: u64,
    deadlocks: u64,
    temp_bytes: u64,
    transaction_age: u64,
    reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Wal {
    records: u64,
    bytes: u64,
    full_page_images: u64,
    buffers_full: u64,
    reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Archives {
    archived: u64,
    failed: u64,
    last_archive: Option<Timestamp>,
    last_failure: Option<Timestamp>,
    reset: Option<Timestamp>,
}

impl Postgres {
    const MODERN: u32 = 190_000;
    pub const QUERY: &str = concat!(include_str!("postgres/modern.sql"), include_str!("postgres.sql"));
    const LEGACY: &str = concat!(include_str!("postgres/legacy.sql"), include_str!("postgres.sql"));

    #[must_use]
    pub const fn query(server_version_num: u32) -> &'static str {
        match server_version_num {
            Self::MODERN.. => Self::QUERY,
            _ => Self::LEGACY,
        }
    }

    #[must_use]
    pub fn psql() -> String { format!("SELECT :SERVER_VERSION_NUM >= {} AS modern \\gset\n\\if :modern\n{};\n\\else\n{};\n\\endif\n", Self::MODERN, Self::QUERY, Self::LEGACY) }

    pub async fn observe(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let current = match connection.server_version_num() {
            Some(version) => version,
            None => {
                let version = sqlx::query_scalar::<_, i32>("SELECT current_setting('server_version_num')::integer").fetch_one(&mut *connection).await?;
                u32::try_from(version).map_err(|error| sqlx::Error::ColumnDecode { index: "server_version_num".to_owned(), source: Box::new(error) })?
            }
        };
        sqlx::query_scalar::<_, Json<Self>>(Self::query(current)).fetch_one(connection).await.map(|Json(sample)| sample)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { crate::records::decode_json(bytes) }
}

impl fmt::Display for Postgres {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = if self.standby { "standby" } else { "primary" };
        writeln!(f, "  PostgreSQL {role} · {}/{} connections, {} active, {} blocked, {} idle in transaction", self.clients, self.max_connections, self.active, self.blocked, self.idle_in_transaction)?;
        writeln!(f, "  PostgreSQL sample {} · {} settings awaiting restart", self.time, self.pending_restart)?;
        (!self.complete_activity).then(|| writeln!(f, "  PostgreSQL activity is limited to visible sessions")).transpose()?;
        [("client transaction", self.oldest_transaction_ms), ("active client statement", self.oldest_statement_ms), ("prepared transaction", self.prepared.oldest_ms)]
            .into_iter()
            .try_for_each(|(name, elapsed)| elapsed.map_or(Ok(()), |elapsed| writeln!(f, "  Oldest {name} {elapsed} ms")))?;
        (!self.wait_events.is_empty())
            .then(|| -> fmt::Result {
                write!(f, "  Active client waits")?;
                self.wait_events.iter().try_for_each(|(class, count)| write!(f, " · {class} {count}"))?;
                writeln!(f)
            })
            .transpose()?;
        self.oldest_lock_wait
            .map(|waiting| -> fmt::Result {
                write!(f, "  Oldest client lock wait {} ms · {} blocking backends", waiting.wait_ms, waiting.blocking_backends)?;
                waiting.prepared_blocker.then(|| write!(f, " · prepared transaction blocks")).transpose()?;
                waiting.oldest_blocker_transaction_ms.map(|age| write!(f, " · oldest blocker transaction {age} ms")).transpose()?;
                writeln!(f)
            })
            .transpose()?;
        writeln!(f, "  Prepared transactions · {}", self.prepared.count)?;
        writeln!(f, "  Replication · {} WAL senders, {} streaming, {} inactive slots, {} invalid slots", self.replicas, self.streaming_replicas, self.inactive_slots, self.invalid_slots)?;
        self.standby
            .then(|| match (self.wal_receiver.as_deref(), self.complete_activity) {
                (Some(receiver), _) => writeln!(f, "  WAL receiver · {receiver}"),
                (None, true) => writeln!(f, "  WAL receiver absent"),
                (None, false) => writeln!(f, "  WAL receiver unavailable"),
            })
            .transpose()?;
        [("span protected by slots", self.retained_wal_bytes), ("headroom before a slot risks loss", self.safe_wal_bytes), ("awaiting replay", self.replay_backlog_bytes)]
            .into_iter()
            .try_for_each(|(name, bytes)| bytes.map_or(Ok(()), |bytes| writeln!(f, "  WAL {name} {bytes} B")))?;
        self.senders.iter().try_for_each(|sender| {
            write!(f, "  WAL sender {} ({})", sender.application, sender.pid)?;
            sender.state.as_deref().map(|state| write!(f, " · {state}")).transpose()?;
            sender.sync_state.as_deref().map(|sync| write!(f, " · {sync}")).transpose()?;
            sender.replay_lag_bytes.map(|bytes| write!(f, " · {bytes} B behind")).transpose()?;
            sender.replay_lag_ms.map(|elapsed| write!(f, " · {elapsed} ms replay lag")).transpose()?;
            writeln!(f)
        })?;
        self.roles.iter().try_for_each(|account| {
            writeln!(f, "  {}/{} · {} connections, {} active, {} idle in transaction", account.database, account.username, account.clients, account.active, account.idle_in_transaction)
        })?;
        self.archives
            .as_ref()
            .map(|archive| -> fmt::Result {
                archive.last_archive.map(|at| writeln!(f, "  Last WAL archive {at}")).transpose()?;
                (archive.failed > 0 || archive.last_failure.is_some())
                    .then(|| -> fmt::Result {
                        write!(f, "  WAL archive failures · {}", archive.failed)?;
                        archive.last_failure.map(|at| write!(f, " · last {at}")).transpose()?;
                        writeln!(f)
                    })
                    .transpose()?;
                Ok(())
            })
            .transpose()?;
        writeln!(f, "  Maintenance · {} vacuums, {} repacks, {} index builds, {} base backups", self.vacuums, self.repacks, self.index_builds, self.backups)
    }
}

impl Postgres {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let waiting = self.oldest_lock_wait.filter(|_| self.complete_activity);
            let gauges = [
                ("postgresql.connection.max", "{connection}", Some(self.max_connections)),
                ("postgresql.clients", "{connection}", self.complete_activity.then_some(self.clients)),
                ("postgresql.active", "{connection}", self.complete_activity.then_some(self.active)),
                ("postgresql.blocked", "{connection}", self.complete_activity.then_some(self.blocked)),
                ("postgresql.idle_in_transaction", "{connection}", self.complete_activity.then_some(self.idle_in_transaction)),
                ("postgresql.oldest_transaction", "ms", self.oldest_transaction_ms.filter(|_| self.complete_activity)),
                ("postgresql.oldest_statement", "ms", self.oldest_statement_ms.filter(|_| self.complete_activity)),
                ("postgresql.prepared_transactions", "{transaction}", Some(self.prepared.count)),
                ("postgresql.oldest_prepared_transaction", "ms", self.prepared.oldest_ms),
                ("postgresql.oldest_lock_wait", "ms", waiting.map(|wait| wait.wait_ms)),
                ("postgresql.oldest_lock_wait.blocking_backends", "{backend}", waiting.map(|wait| wait.blocking_backends)),
                ("postgresql.oldest_lock_wait.prepared_blocker", "1", waiting.map(|wait| u64::from(wait.prepared_blocker))),
                ("postgresql.oldest_lock_wait.oldest_blocker_transaction", "ms", waiting.and_then(|wait| wait.oldest_blocker_transaction_ms)),
                ("postgresql.standby", "1", Some(u64::from(self.standby))),
                ("postgresql.replicas", "{replica}", Some(self.replicas)),
                ("postgresql.streaming_replicas", "{replica}", self.complete_activity.then_some(self.streaming_replicas)),
                ("postgresql.wal_receiver_streaming", "1", (self.standby && self.complete_activity).then(|| u64::from(self.wal_receiver.as_deref() == Some("streaming")))),
                ("postgresql.inactive_slots", "{slot}", Some(self.inactive_slots)),
                ("postgresql.invalid_slots", "{slot}", Some(self.invalid_slots)),
                ("postgresql.replay_backlog", "By", self.replay_backlog_bytes),
                ("postgresql.retained_wal", "By", self.retained_wal_bytes),
                ("postgresql.safe_wal", "By", self.safe_wal_bytes),
                ("postgresql.vacuums", "{operation}", Some(self.vacuums)),
                ("postgresql.repacks", "{operation}", Some(self.repacks)),
                ("postgresql.index_builds", "{operation}", Some(self.index_builds)),
                ("postgresql.base_backups", "{operation}", Some(self.backups)),
                ("postgresql.pending_restart", "{setting}", Some(self.pending_restart)),
            ]
            .into_iter()
            .filter_map(move |(name, unit, value)| series(name, unit).reading(number(value?), None));
            let waits = series("postgresql.active_waiting", "{connection}");
            let waits = self
                .complete_activity
                .then(|| waits.metric(self.wait_events.iter().map(|(class, count)| waits.point(number(*count), [KeyValue::new("postgresql.wait.class", class.clone())])).collect(), None))
                .flatten();
            let locks: [(_, _, fn(&LockStatistics) -> Option<u64>); 3] = [
                ("postgresql.lock.completed_waits", "{wait}", |stats: &LockStatistics| Some(stats.waits)),
                ("postgresql.lock.completed_wait_time", "us", |stats: &LockStatistics| Some(stats.wait_microseconds)),
                ("postgresql.lock.fastpath_exceeded", "{lock}", |stats: &LockStatistics| stats.fastpath_exceeded),
            ];
            let locks = locks.into_iter().filter_map(move |(name, unit, read)| {
                let metric = series(name, unit);
                metric.metric(
                    self.lock_waits.iter().filter_map(|(kind, stats)| Some(metric.since(stats.reset).point(number(read(stats)?), [KeyValue::new("postgresql.lock.type", kind.clone())]))).collect(),
                    Some(true),
                )
            });
            let databases: [(_, _, fn(&Database) -> u64, _); 7] = [
                ("postgresql.database.commits", "{transaction}", |data| data.commits, Some(true)),
                ("postgresql.database.rollbacks", "{transaction}", |data| data.rollbacks, Some(true)),
                ("postgresql.database.blocks_read", "{block}", |data| data.blocks_read, Some(true)),
                ("postgresql.database.blocks_hit", "{block}", |data| data.blocks_hit, Some(true)),
                ("postgresql.database.deadlocks", "{deadlock}", |data| data.deadlocks, Some(true)),
                ("postgresql.database.temp_bytes", "By", |data| data.temp_bytes, Some(true)),
                ("postgresql.database.transaction_age", "{transaction}", |data| data.transaction_age, None),
            ];
            let databases = databases.into_iter().filter_map(move |(name, unit, read, kind)| {
                let metric = series(name, unit);
                metric.metric(self.databases.iter().map(|(db, stats)| metric.since(kind.and(stats.reset)).point(number(read(stats)), [KeyValue::new(DB_NAMESPACE, db.clone())])).collect(), kind)
            });
            let states: [(_, fn(&RoleActivity) -> u64); 3] = [("all", |role| role.clients), ("active", |role| role.active), ("idle_in_transaction", |role| role.idle_in_transaction)];
            let roles = series("postgresql.role.connections", "{connection}");
            let roles = self
                .complete_activity
                .then(|| {
                    roles.metric(
                        self.roles
                            .iter()
                            .flat_map(|role| {
                                states.into_iter().map(move |(state, read)| {
                                    roles.point(
                                        number(read(role)),
                                        [
                                            KeyValue::new(DB_NAMESPACE, role.database.clone()),
                                            KeyValue::new("postgresql.role", role.username.clone()),
                                            KeyValue::new("postgresql.connection.state", state),
                                        ],
                                    )
                                })
                            })
                            .collect(),
                        None,
                    )
                })
                .flatten();
            let replicas: [(_, _, fn(&Sender) -> Option<u64>); 4] = [
                ("postgresql.replication.write_lag", "ms", |sender| sender.write_lag_ms),
                ("postgresql.replication.flush_lag", "ms", |sender| sender.flush_lag_ms),
                ("postgresql.replication.replay_lag", "ms", |sender| sender.replay_lag_ms),
                ("postgresql.replication.replay_backlog", "By", |sender| sender.replay_lag_bytes),
            ];
            let senders = if self.complete_activity { self.senders.as_slice() } else { &[] };
            let replicas = replicas.into_iter().filter_map(move |(name, unit, read)| {
                let metric = series(name, unit);
                metric.metric(
                    senders
                        .iter()
                        .filter_map(|sender| {
                            Some(metric.point(
                                number(read(sender)?),
                                [KeyValue::new("postgresql.replication.application", sender.application.clone()), KeyValue::new("postgresql.backend.pid", i64::from(sender.pid))],
                            ))
                        })
                        .collect(),
                    None,
                )
            });
            let wal = self.wal.iter().flat_map(move |wal| {
                [
                    ("postgresql.wal.records", "{record}", wal.records),
                    ("postgresql.wal.bytes", "By", wal.bytes),
                    ("postgresql.wal.full_page_images", "{image}", wal.full_page_images),
                    ("postgresql.wal.buffers_full", "{event}", wal.buffers_full),
                ]
                .into_iter()
                .filter_map(move |(name, unit, value)| series(name, unit).since(wal.reset).reading(number(value), Some(true)))
            });
            let observed = self.time;
            let archive_age = move |at: Option<Timestamp>| at.filter(|stamp| *stamp <= observed).map(|stamp| observed.duration_since(stamp).unsigned_abs().as_secs());
            let archives = self.archives.iter().flat_map(move |archive| {
                [
                    ("postgresql.archiver.archived", "{segment}", Some(archive.archived), Some(true)),
                    ("postgresql.archiver.failed", "{segment}", Some(archive.failed), Some(true)),
                    ("postgresql.archiver.last_archive_age", "s", archive_age(archive.last_archive), None),
                    ("postgresql.archiver.last_failure_age", "s", archive_age(archive.last_failure), None),
                ]
                .into_iter()
                .filter_map(move |(name, unit, value, kind)| series(name, unit).since(kind.and(archive.reset)).reading(number(value?), kind))
            });
            gauges.chain(waits).chain(locks).chain(databases).chain(roles).chain(replicas).chain(wal).chain(archives)
        })
    }
}
