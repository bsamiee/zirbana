use core::cmp::Reverse;
use core::fmt;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use itertools::{Itertools, chain};
use jiff::{SignedDuration, Timestamp, Unit};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Sample: DeserializeOwned + Send + Unpin + 'static {
    const QUERY: &'static str;

    fn observe(connection: &mut PgConnection) -> impl Future<Output = Result<Self, PostgresError>> + Send {
        async move {
            let Json(sample) = sqlx::query_scalar::<_, Json<Self>>(Self::QUERY).fetch_one(connection).await?;
            Ok(sample)
        }
    }

    fn from_json(answer: &[u8]) -> Result<Self, PostgresError> { PostgresError::decode("psql", answer) }
}

// --- [SERVER]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ServerSample {
    pub time: Timestamp,
    pub version: u32,
    pub has_monitor_privileges: bool,
    pub max_connections: u64,
    pub reserved_connections: u64,
    pub exhausted_roles: BTreeMap<String, u64>,
    pub backends: Vec<Backends>,
    pub oldest_transaction: Option<Session>,
    pub oldest_statement: Option<Session>,
    pub oldest_lock_wait: Option<LockWait>,
    pub lock_waits: BTreeMap<String, LockActivity>,
    pub prepared: Vec<PreparedTransaction>,
    pub senders: Vec<WalSender>,
    pub standby: Option<Standby>,
    pub slots: Vec<Slot>,
    pub maintenance: BTreeMap<String, u64>,
    pub pending_restart: Vec<String>,
    pub databases: BTreeMap<String, DatabaseActivity>,
    pub checksums: Option<Checksums>,
    pub checkpoints: Checkpoints,
    pub wal: WalActivity,
    pub archives: Option<ArchiverActivity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Checkpoints {
    pub scheduled: u64,
    pub requested: u64,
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

// --- [SESSIONS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Backends {
    pub database: String,
    pub role: Option<String>,
    pub kind: String,
    pub state: String,
    pub wait_event_type: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Session {
    pub pid: u32,
    pub kind: String,
    pub database: Option<String>,
    pub role: Option<String>,
    pub application: Option<String>,
    pub state: String,
    pub wait_event_type: String,
    pub transaction: Option<f64>,
    pub statement: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct LockActivity {
    pub waits: u64,
    pub wait_seconds: f64,
    pub fastpath_exceeded: u64,
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct LockWait {
    pub waited: f64,
    pub blocking_backends: u64,
    pub prepared_blocker: bool,
    pub blocker: Option<Session>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PreparedTransaction {
    pub name: String,
    pub database: String,
    pub transaction: f64,
}

// --- [REPLICATION]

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

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Standby {
    pub receiver: Option<String>,
    pub replay_backlog_bytes: Option<u64>,
    pub replay_delay: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Slot {
    pub name: String,
    pub state: SlotState,
    pub invalidation_reason: Option<String>,
    pub inactive: Option<f64>,
    pub retained_wal_bytes: Option<u64>,
    pub safe_wal_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum SlotState {
    Active,
    Synced,
    Inactive,
    Invalid,
}

// --- [DATABASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DatabaseActivity {
    pub commits: u64,
    pub rollbacks: u64,
    pub blocks_read: u64,
    pub blocks_hit: u64,
    pub deadlocks: u64,
    pub temp_bytes: u64,
    pub transaction_age: u64,
    pub multixact_age: u64,
    pub nears_wraparound: bool,
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Checksums {
    pub failures: u64,
    pub databases: Vec<String>,
    pub last_failure: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DatabaseSizes {
    pub time: Timestamp,
    pub databases: BTreeMap<String, u64>,
}

// --- [PROBLEMS]

#[derive(Debug, Clone, Copy, PartialEq, derive_more::Display)]
pub enum Problem<'sample> {
    #[display("{} checksum failures in {}. Its storage returns damaged pages", _0.failures, _0.databases.iter().format(", "))]
    DamagedPages(&'sample Checksums),
    #[display("Database {database} stops accepting writes near 2 billion transactions, and is {} transactions and {} multixacts behind. Vacuum it", activity.transaction_age, activity.multixact_age)]
    Wraparound { database: &'sample str, activity: &'sample DatabaseActivity },
    #[display("New connections are refused{}", _0.map_or_default(|held| format!(". {} of {} are {}", held.count, held.role.as_deref().unwrap_or("unknown"), held.state)))]
    NoConnections(Option<&'sample Backends>),
    #[display("New connections of role {role} are refused beyond its limit of {limit}")]
    NoRoleConnections { role: &'sample str, limit: u64 },
    #[display(
        "A lock has been awaited for {}, held by {}",
        elapsed(_0.waited),
        _0.blocker.as_ref().map_or_else(|| if _0.prepared_blocker { "a prepared transaction" } else { "a session that ended" }.to_owned(), Session::to_string)
    )]
    Blocked(&'sample LockWait),
    #[display("WAL archiving failed at {last_failure}. {}", last_archive.map_or_else(|| "No success is recorded".to_owned(), |at| format!("It last succeeded at {at}")))]
    Archiving { last_failure: Timestamp, last_archive: Option<Timestamp> },
    #[display("No WAL is received from the primary{}", _0.replay_delay.map_or_default(|delay| format!(". The data is {} old", elapsed(delay))))]
    Disconnected(&'sample Standby),
    #[display("Replication {_0}")]
    Slot(&'sample Slot),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sample for ServerSample {
    const QUERY: &'static str = include_str!("statistics.sql");
}

impl Sample for DatabaseSizes {
    const QUERY: &'static str = "select json_build_object('time', statement_timestamp(), 'databases', coalesce(json_object_agg(datname, pg_database_size(oid)), '{}'))
        from pg_catalog.pg_database where not datistemplate
        and (has_database_privilege(oid, 'CONNECT') or pg_has_role('pg_read_all_stats', 'USAGE') and has_database_privilege(oid, 'CONNECT') is not null)";
}

impl ServerSample {
    pub fn clients(&self) -> impl Iterator<Item = &Backends> { self.backends.iter().filter(|backends| backends.kind == "client backend") }

    #[must_use]
    pub const fn available_connections(&self) -> u64 { self.max_connections.saturating_sub(self.reserved_connections) }

    pub fn problems(&self) -> impl Iterator<Item = Problem<'_>> {
        let connected = self.clients().map(|backends| backends.count).sum::<u64>();
        chain!(
            self.checksums.iter().filter(|checksums| checksums.failures > 0).map(Problem::DamagedPages),
            self.databases.iter().filter(|(_, activity)| activity.nears_wraparound).map(|(database, activity)| Problem::Wraparound { database, activity }),
            (connected >= self.available_connections()).then(|| Problem::NoConnections(self.clients().max_by_key(|backends| backends.count))),
            self.exhausted_roles.iter().map(|(role, &limit)| Problem::NoRoleConnections { role, limit }),
            self.oldest_lock_wait.iter().map(Problem::Blocked),
            self.archives.iter().filter_map(|&ArchiverActivity { last_archive, last_failure, .. }| {
                last_failure.filter(|failure| last_archive.is_none_or(|success| success < *failure)).map(|last_failure| Problem::Archiving { last_failure, last_archive })
            }),
            self.standby.iter().filter(|standby| standby.receiver.is_none()).map(Problem::Disconnected),
            self.slots.iter().filter(|slot| slot.is_at_risk()).sorted_by_key(|slot| Reverse(slot.retained_wal_bytes)).map(Problem::Slot),
        )
    }
}

impl Slot {
    #[must_use]
    pub fn is_at_risk(&self) -> bool { matches!(self.state, SlotState::Inactive | SlotState::Invalid) || self.safe_wal_bytes == Some(0) }
}

// --- [TEXT]

fn elapsed(seconds: f64) -> impl fmt::Display {
    let unit = match seconds {
        ..1.0 => Unit::Millisecond,
        _ => Unit::Second,
    };
    let length = SignedDuration::try_from_secs_f64(seconds).and_then(|length| length.round(unit)).unwrap_or(SignedDuration::MAX);
    fmt::from_fn(move |out| write!(out, "{length:#}"))
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind, self.pid)?;
        self.role.iter().try_for_each(|role| write!(f, " of {role}"))?;
        self.database.iter().try_for_each(|database| write!(f, " on {database}"))?;
        self.application.iter().filter(|application| !application.is_empty()).try_for_each(|application| write!(f, " ({application})"))?;
        write!(f, ", {}", self.state)?;
        self.transaction.iter().try_for_each(|&transaction| write!(f, " with a transaction open for {}", elapsed(transaction)))
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "slot {} is {}", self.name, self.state)?;
        self.invalidation_reason.iter().try_for_each(|reason| write!(f, " ({reason}). Its consumer needs a new copy"))?;
        self.inactive.iter().try_for_each(|&inactive| write!(f, " for {}", elapsed(inactive)))?;
        self.retained_wal_bytes.iter().try_for_each(|&bytes| write!(f, " and keeps {} of WAL", ByteSize(bytes)))?;
        self.safe_wal_bytes.iter().try_for_each(|&bytes| write!(f, ", {} before it is lost", ByteSize(bytes)))
    }
}

impl fmt::Display for WalSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {}", self.application.as_deref().unwrap_or("unknown"), self.client)?;
        [&self.state, &self.sync_state].into_iter().flatten().try_for_each(|state| write!(f, ", {state}"))?;
        self.replay_lag_bytes.iter().try_for_each(|&bytes| write!(f, ", {} behind", ByteSize(bytes)))?;
        self.replay_lag.iter().try_for_each(|&lag| write!(f, ", {} replay lag", elapsed(lag)))
    }
}

impl fmt::Display for ServerSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let clients = |selected: fn(&Backends) -> bool| self.clients().filter(|backends| selected(backends)).map(|backends| backends.count).sum::<u64>();
        write!(f, "  PostgreSQL {}.{} {} at {} · ", self.version / 10_000, self.version % 10_000, if self.standby.is_some() { "standby" } else { "primary" }, self.time)?;
        if self.has_monitor_privileges {
            writeln!(
                f,
                "{} of {} connections, {} active, {} idle in transaction, {} waiting for a lock",
                clients(|_| true),
                self.available_connections(),
                clients(|backends| backends.state == "active"),
                clients(|backends| backends.state.starts_with("idle in transaction")),
                clients(|backends| backends.wait_event_type == "Lock")
            )
        } else {
            writeln!(f, "sessions, locks and replication are hidden from a role without pg_read_all_stats")
        }?;
        self.problems().try_for_each(|problem| writeln!(f, "  Problem: {problem}"))?;
        self.oldest_transaction.iter().try_for_each(|session| writeln!(f, "  Oldest transaction: {session}"))?;
        self.oldest_statement
            .iter()
            .filter_map(|session| Some((session, session.statement?)))
            .try_for_each(|(session, statement)| writeln!(f, "  Oldest statement: {}, by {session}", elapsed(statement)))?;
        self.prepared.iter().try_for_each(|PreparedTransaction { name, database, transaction }| writeln!(f, "  Prepared transaction: `{name}` on {database} for {}", elapsed(*transaction)))?;
        self.standby.iter().filter_map(|standby| Some((standby, standby.receiver.as_ref()?))).try_for_each(|(standby, receiver)| {
            write!(f, "  Replay: {receiver}")?;
            standby.replay_backlog_bytes.iter().try_for_each(|&bytes| write!(f, ", {} waiting", ByteSize(bytes)))?;
            standby.replay_delay.iter().try_for_each(|&delay| write!(f, ", {} behind", elapsed(delay)))?;
            writeln!(f)
        })?;
        self.senders.iter().try_for_each(|sender| writeln!(f, "  Standby or subscriber: {sender}"))?;
        self.maintenance.iter().try_for_each(|(command, running)| writeln!(f, "  Maintenance: {running} {command}"))?;
        (!self.pending_restart.is_empty()).then(|| writeln!(f, "  Settings awaiting a restart: {}", self.pending_restart.iter().format(", "))).transpose().map(drop)
    }
}

impl fmt::Display for DatabaseSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.databases.iter().sorted_by_key(|(_, bytes)| Reverse(**bytes)).try_for_each(|(database, bytes)| writeln!(f, "  Database {database}: {}", ByteSize(*bytes)))
    }
}
