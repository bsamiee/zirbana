use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use serde::{Deserialize, Serialize};
use sqlx::PgExecutor;
use sqlx::types::Json;

use crate::measurements::{Series, number};
use crate::otlp::unix_nanos;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct LockStatistics {
    pub waits: u64,
    pub wait_microseconds: u64,
    pub reset: Option<Timestamp>,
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

impl Postgres {
    pub const QUERY: &str = include_str!("postgres.sql");

    pub async fn observe<'connection>(executor: impl PgExecutor<'connection>) -> Result<Self, sqlx::Error> {
        sqlx::query_scalar::<_, Json<Self>>(Self::QUERY).fetch_one(executor).await.map(|Json(sample)| sample)
    }
}

impl fmt::Display for Postgres {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = match self.standby {
            true => "standby",
            false => "primary",
        };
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
            .map(|lock| -> fmt::Result {
                write!(f, "  Oldest client lock wait {} ms · {} blocking backends", lock.wait_ms, lock.blocking_backends)?;
                lock.prepared_blocker.then(|| write!(f, " · prepared transaction blocks")).transpose()?;
                lock.oldest_blocker_transaction_ms.map(|age| write!(f, " · oldest blocker transaction {age} ms")).transpose()?;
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
        writeln!(f, "  Maintenance · {} vacuums, {} repacks, {} index builds, {} base backups", self.vacuums, self.repacks, self.index_builds, self.backups)
    }
}

impl Postgres {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let lock = self.oldest_lock_wait.filter(|_| self.complete_activity);
            let gauges = [
                ("postgresql.connection.max", "{connection}", Some(self.max_connections)),
                ("zirbana.postgresql.clients", "{connection}", self.complete_activity.then_some(self.clients)),
                ("zirbana.postgresql.active", "{connection}", self.complete_activity.then_some(self.active)),
                ("zirbana.postgresql.blocked", "{connection}", self.complete_activity.then_some(self.blocked)),
                ("zirbana.postgresql.idle_in_transaction", "{connection}", self.complete_activity.then_some(self.idle_in_transaction)),
                ("zirbana.postgresql.oldest_transaction", "ms", self.oldest_transaction_ms.filter(|_| self.complete_activity)),
                ("zirbana.postgresql.oldest_statement", "ms", self.oldest_statement_ms.filter(|_| self.complete_activity)),
                ("zirbana.postgresql.prepared_transactions", "{transaction}", Some(self.prepared.count)),
                ("zirbana.postgresql.oldest_prepared_transaction", "ms", self.prepared.oldest_ms),
                ("zirbana.postgresql.oldest_lock_wait", "ms", lock.map(|wait| wait.wait_ms)),
                ("zirbana.postgresql.oldest_lock_wait.blocking_backends", "{backend}", lock.map(|wait| wait.blocking_backends)),
                ("zirbana.postgresql.oldest_lock_wait.prepared_blocker", "1", lock.map(|wait| u64::from(wait.prepared_blocker))),
                ("zirbana.postgresql.oldest_lock_wait.oldest_blocker_transaction", "ms", lock.and_then(|wait| wait.oldest_blocker_transaction_ms)),
                ("zirbana.postgresql.standby", "1", Some(u64::from(self.standby))),
                ("zirbana.postgresql.replicas", "{replica}", Some(self.replicas)),
                ("zirbana.postgresql.streaming_replicas", "{replica}", self.complete_activity.then_some(self.streaming_replicas)),
                ("zirbana.postgresql.wal_receiver_streaming", "1", (self.standby && self.complete_activity).then(|| u64::from(self.wal_receiver.as_deref() == Some("streaming")))),
                ("zirbana.postgresql.inactive_slots", "{slot}", Some(self.inactive_slots)),
                ("zirbana.postgresql.invalid_slots", "{slot}", Some(self.invalid_slots)),
                ("zirbana.postgresql.replay_backlog", "By", self.replay_backlog_bytes),
                ("zirbana.postgresql.retained_wal", "By", self.retained_wal_bytes),
                ("zirbana.postgresql.safe_wal", "By", self.safe_wal_bytes),
                ("zirbana.postgresql.vacuums", "{operation}", Some(self.vacuums)),
                ("zirbana.postgresql.repacks", "{operation}", Some(self.repacks)),
                ("zirbana.postgresql.index_builds", "{operation}", Some(self.index_builds)),
                ("zirbana.postgresql.base_backups", "{operation}", Some(self.backups)),
                ("zirbana.postgresql.pending_restart", "{setting}", Some(self.pending_restart)),
            ]
            .into_iter()
            .filter_map(move |(name, unit, value)| series(name, unit).reading(number(value?), None));
            let waits = series("zirbana.postgresql.active_waiting", "{connection}");
            let waits = self
                .complete_activity
                .then(|| waits.metric(self.wait_events.iter().map(|(class, count)| waits.point(number(*count), [KeyValue::new("postgresql.wait.class", class.clone())])).collect(), None))
                .flatten();
            let locks =
                [("zirbana.postgresql.lock.completed_waits", "{wait}", false), ("zirbana.postgresql.lock.completed_wait_time", "us", true)].into_iter().filter_map(move |(name, unit, duration)| {
                    let metric = series(name, unit);
                    let points = self
                        .lock_waits
                        .iter()
                        .map(|(kind, stats)| {
                            let value = if duration { stats.wait_microseconds } else { stats.waits };
                            metric.since(stats.reset).point(number(value), [KeyValue::new("postgresql.lock.type", kind.clone())])
                        })
                        .collect();
                    metric.metric(points, Some(true))
                });
            gauges.chain(waits).chain(locks)
        })
    }
}
