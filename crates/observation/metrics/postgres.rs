use core::fmt;
use std::collections::BTreeMap;

use bollard::models::ExecConfig;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_docker::Docker;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Postgres {
    pub time: Timestamp,
    pub version: u32,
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

impl Postgres {
    pub(super) async fn observe(docker: &Docker, id: &str) -> Result<Self, String> {
        let command = ["psql", "-XqAt", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-c", include_str!("postgres.sql")];
        let options = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
        let output = docker.output(id, options).await.map_err(|error| error.to_string())?;
        zirbana_document::read(&output).map_err(|error| error.to_string())
    }
}

impl fmt::Display for Postgres {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = if self.standby { "standby" } else { "primary" };
        writeln!(f, "  PostgreSQL {role} · {}/{} connections, {} active, {} blocked, {} idle in transaction", self.clients, self.max_connections, self.active, self.blocked, self.idle_in_transaction)?;
        writeln!(f, "  PostgreSQL sample {} · {} settings awaiting restart", self.time, self.pending_restart)?;
        if let Some(age) = self.oldest_transaction_ms {
            writeln!(f, "  Oldest client transaction {age} ms")?;
        }
        if let Some(age) = self.oldest_statement_ms {
            writeln!(f, "  Oldest active client statement {age} ms")?;
        }
        if !self.wait_events.is_empty() {
            write!(f, "  Active client waits")?;
            for (class, count) in &self.wait_events {
                write!(f, " · {class} {count}")?;
            }
            writeln!(f)?;
        }
        if let Some(lock) = self.oldest_lock_wait {
            write!(f, "  Oldest client lock wait {} ms · {} blocking backends", lock.wait_ms, lock.blocking_backends)?;
            if lock.prepared_blocker {
                write!(f, " · prepared transaction blocks")?;
            }
            if let Some(age) = lock.oldest_blocker_transaction_ms {
                write!(f, " · oldest blocker transaction {age} ms")?;
            }
            writeln!(f)?;
        }
        writeln!(f, "  Replication · {} WAL senders, {} streaming, {} inactive slots, {} invalid slots", self.replicas, self.streaming_replicas, self.inactive_slots, self.invalid_slots)?;
        if self.standby {
            writeln!(f, "  WAL receiver · {}", self.wal_receiver.as_deref().unwrap_or("absent"))?;
        }
        if let Some(bytes) = self.retained_wal_bytes {
            writeln!(f, "  WAL span protected by slots {bytes} B")?;
        }
        if let Some(bytes) = self.safe_wal_bytes {
            writeln!(f, "  WAL headroom before a slot risks loss {bytes} B")?;
        }
        if let Some(bytes) = self.replay_backlog_bytes {
            writeln!(f, "  WAL awaiting replay {bytes} B")?;
        }
        writeln!(f, "  Maintenance · {} vacuums, {} repacks, {} index builds, {} base backups", self.vacuums, self.repacks, self.index_builds, self.backups)
    }
}
