use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::tools::decode;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "opentelemetry")]
mod metrics;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ServerSample {
    pub time: Timestamp,
    pub version: u32,
    pub has_monitor_privileges: bool,
    pub max_connections: u64,
    pub clients: u64,
    pub active: u64,
    pub idle_in_transaction: u64,
    pub blocked: u64,
    pub oldest_transaction_ms: Option<u64>,
    pub oldest_statement_ms: Option<u64>,
    pub wait_events: BTreeMap<String, u64>,
    pub lock_waits: BTreeMap<String, LockActivity>,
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
    pub senders: Vec<WalSender>,
    pub roles: Vec<RoleActivity>,
    pub databases: BTreeMap<String, DatabaseActivity>,
    pub wal: Option<WalActivity>,
    pub archives: Option<ArchiverActivity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct LockActivity {
    pub waits: u64,
    pub wait_microseconds: u64,
    pub reset: Option<Timestamp>,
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
pub struct WalSender {
    pub application: String,
    pub pid: u32,
    pub state: Option<String>,
    pub sync_state: Option<String>,
    pub write_lag_ms: Option<u64>,
    pub flush_lag_ms: Option<u64>,
    pub replay_lag_ms: Option<u64>,
    pub replay_lag_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RoleActivity {
    pub database: String,
    pub username: String,
    pub clients: u64,
    pub active: u64,
    pub idle_in_transaction: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DatabaseActivity {
    pub commits: u64,
    pub rollbacks: u64,
    pub blocks_read: u64,
    pub blocks_hit: u64,
    pub deadlocks: u64,
    pub temp_bytes: u64,
    pub transaction_age: u64,
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WalActivity {
    pub records: u64,
    pub bytes: u64,
    pub full_page_images: u64,
    pub buffers_full: u64,
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ArchiverActivity {
    pub archived: u64,
    pub failed: u64,
    pub last_archive: Option<Timestamp>,
    pub last_failure: Option<Timestamp>,
    pub reset: Option<Timestamp>,
}

impl fmt::Display for ServerSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = if self.standby { "standby" } else { "primary" };
        writeln!(f, "  PostgreSQL {role} · {}/{} connections, {} active, {} blocked, {} idle in transaction", self.clients, self.max_connections, self.active, self.blocked, self.idle_in_transaction)?;
        writeln!(f, "  PostgreSQL sample {} · {} settings awaiting restart", self.time, self.pending_restart)?;
        (!self.has_monitor_privileges).then(|| writeln!(f, "  PostgreSQL activity is limited to visible sessions")).transpose()?;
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
            .then(|| match (self.wal_receiver.as_deref(), self.has_monitor_privileges) {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub const QUERY: &str = include_str!("statistics.sql");

    pub async fn observe(connection: &mut PgConnection) -> Result<Self, sqlx::Error> { sqlx::query_scalar::<_, Json<Self>>(Self::QUERY).fetch_one(connection).await.map(|Json(statistics)| statistics) }

    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { decode(bytes) }
}
