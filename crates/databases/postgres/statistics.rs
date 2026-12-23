use core::fmt;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::tools::decode;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "opentelemetry")]
mod metrics;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ServerSample {
    pub time: Timestamp,
    pub version: u32,
    pub has_monitor_privileges: bool,
    pub standby: bool,
    pub max_connections: u64,
    pub oldest_transaction: Option<f64>,
    pub oldest_statement: Option<f64>,
    pub backends: Vec<Backends>,
    pub lock_waits: BTreeMap<String, LockActivity>,
    pub oldest_lock_wait: Option<LockWait>,
    pub prepared: PreparedTransactions,
    pub senders: Vec<WalSender>,
    pub wal_receiver: Option<String>,
    pub inactive_slots: u64,
    pub invalid_slots: u64,
    pub replay_backlog_bytes: Option<u64>,
    pub retained_wal_bytes: Option<u64>,
    pub safe_wal_bytes: Option<u64>,
    pub maintenance: BTreeMap<String, u64>,
    pub pending_restart: u64,
    pub databases: BTreeMap<String, DatabaseActivity>,
    pub wal: WalActivity,
    pub archives: ArchiverActivity,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Backends {
    pub database: String,
    pub role: Option<String>,
    pub kind: String,
    pub state: String,
    pub wait_event_type: String,
    pub count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct LockActivity {
    pub waits: u64,
    pub wait_seconds: f64,
    pub fastpath_exceeded: u64,
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct LockWait {
    pub waited: f64,
    pub blocking_backends: u64,
    pub prepared_blocker: bool,
    pub oldest_blocker_transaction: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct PreparedTransactions {
    pub count: u64,
    pub oldest: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct WalSender {
    pub client: String,
    pub application: Option<String>,
    pub pid: u32,
    pub state: Option<String>,
    pub sync_state: Option<String>,
    pub write_lag: Option<f64>,
    pub flush_lag: Option<f64>,
    pub replay_lag: Option<f64>,
    pub replay_lag_bytes: Option<u64>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub const QUERY: &str = include_str!("statistics.sql");

    pub async fn observe(connection: &mut PgConnection) -> Result<Self, sqlx::Error> { sqlx::query_scalar::<_, Json<Self>>(Self::QUERY).fetch_one(connection).await.map(|Json(sample)| sample) }

    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { decode(bytes) }

    pub fn clients(&self) -> impl Iterator<Item = &Backends> { self.backends.iter().filter(|backends| backends.kind == "client backend") }
}

impl fmt::Display for ServerSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let clients = |selected: fn(&Backends) -> bool| self.clients().filter(|backends| selected(backends)).map(|backends| backends.count).sum::<u64>();
        writeln!(
            f,
            "  PostgreSQL {} · {}/{} connections, {} active, {} blocked, {} idle in transaction",
            if self.standby { "standby" } else { "primary" },
            clients(|_| true),
            self.max_connections,
            clients(|backends| backends.state == "active"),
            clients(|backends| backends.wait_event_type == "Lock"),
            clients(|backends| backends.state.starts_with("idle in transaction"))
        )?;
        writeln!(f, "  PostgreSQL sample {} · {} settings awaiting restart", self.time, self.pending_restart)?;
        (!self.has_monitor_privileges).then(|| writeln!(f, "  PostgreSQL activity is limited to visible sessions")).transpose()?;
        [("client transaction", self.oldest_transaction), ("active client statement", self.oldest_statement), ("prepared transaction", self.prepared.oldest)]
            .into_iter()
            .try_for_each(|(name, elapsed)| elapsed.map_or(Ok(()), |elapsed| writeln!(f, "  Oldest {name} {elapsed:.3} s")))?;
        self.clients()
            .map(|backends| ((&backends.database, &backends.role, &backends.state, &backends.wait_event_type), backends.count))
            .try_for_each(|((database, role, state, wait), count)| writeln!(f, "  {database}/{} · {count} {state}, waiting on {wait}", role.as_deref().unwrap_or("unknown")))?;
        self.oldest_lock_wait
            .map(|wait| -> fmt::Result {
                write!(f, "  Oldest client lock wait {:.3} s · {} blocking backends", wait.waited, wait.blocking_backends)?;
                wait.prepared_blocker.then(|| write!(f, " · prepared transaction blocks")).transpose()?;
                wait.oldest_blocker_transaction.map(|age| write!(f, " · oldest blocker transaction {age:.3} s")).transpose()?;
                writeln!(f)
            })
            .transpose()?;
        writeln!(f, "  Prepared transactions · {}", self.prepared.count)?;
        writeln!(f, "  Replication · {} WAL senders, {} inactive slots, {} invalid slots", self.senders.len(), self.inactive_slots, self.invalid_slots)?;
        self.standby.then(|| writeln!(f, "  WAL receiver {}", self.wal_receiver.as_deref().unwrap_or(if self.has_monitor_privileges { "absent" } else { "unavailable" }))).transpose()?;
        [("span protected by slots", self.retained_wal_bytes), ("headroom before a slot risks loss", self.safe_wal_bytes), ("awaiting replay", self.replay_backlog_bytes)]
            .into_iter()
            .try_for_each(|(name, bytes)| bytes.map_or(Ok(()), |bytes| writeln!(f, "  WAL {name} {bytes} B")))?;
        self.senders.iter().try_for_each(|sender| {
            write!(f, "  WAL sender {} ({})", sender.application.as_deref().unwrap_or("unknown"), sender.pid)?;
            [&sender.state, &sender.sync_state].into_iter().flatten().try_for_each(|state| write!(f, " · {state}"))?;
            sender.replay_lag_bytes.map(|bytes| write!(f, " · {bytes} B behind")).transpose()?;
            sender.replay_lag.map(|elapsed| write!(f, " · {elapsed:.3} s replay lag")).transpose()?;
            writeln!(f)
        })?;
        let ArchiverActivity { failed, last_archive, last_failure, .. } = &self.archives;
        last_archive.map(|at| writeln!(f, "  Last WAL archive {at}")).transpose()?;
        last_failure.map(|at| writeln!(f, "  WAL archive failures · {failed} · last {at}")).transpose()?;
        writeln!(f, "  Maintenance · {}", self.maintenance.iter().format_with(", ", |(command, running), out| out(&format_args!("{command} {running}"))))
    }
}
