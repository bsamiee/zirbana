use core::cmp::Reverse;
use core::fmt;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use futures::TryFutureExt;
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
        sqlx::query_scalar(Self::QUERY).fetch_one(connection).map_ok(|Json(sample)| sample).err_into()
    }
}

// --- [SERVER]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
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
    pub maintenance: Vec<String>,
    pub pending_restart: Vec<String>,
    pub databases: BTreeMap<String, DatabaseActivity>,
    pub checksums: Option<Checksums>,
    pub checkpoints: Checkpoints,
    pub wal: WalActivity,
    pub archives: Option<ArchiverActivity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Checkpoints {
    pub scheduled: u64,
    pub requested: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WalActivity {
    pub records: u64,
    pub bytes: u64,
    pub full_page_images: u64,
    pub buffers_full: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ArchiverActivity {
    pub archived: u64,
    pub failed: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub last_archive: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub last_failure: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
}

// --- [SESSIONS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Backends {
    pub database: String,
    pub role: Option<String>,
    pub kind: String,
    pub state: String,
    pub wait_event_type: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{kind} {pid}{}{}{}, {state}{}",
    role.as_ref().map_or_default(|name| format!(" of {name}")),
    database.as_ref().map_or_default(|name| format!(" on {name}")),
    application.as_ref().filter(|name| !name.is_empty()).map_or_default(|name| format!(" ({name})")),
    transaction.map_or_default(|seconds| format!(" with a transaction open for {}", elapsed(seconds)))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockActivity {
    pub waits: u64,
    pub wait_seconds: f64,
    pub fastpath_exceeded: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockWait {
    pub waited: f64,
    pub blockers: u64,
    pub has_prepared_blocker: bool,
    pub blocker: Option<Session>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display("`{name}` on {database} for {}", elapsed(*transaction))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PreparedTransaction {
    pub name: String,
    pub database: String,
    pub transaction: f64,
}

// --- [REPLICATION]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{} at {client}{}{}{}",
    application.as_deref().unwrap_or("unknown"),
    [state, sync_state].into_iter().flatten().format_with("", |held, out| out(&format_args!(", {held}"))),
    replay_lag_bytes.map_or_default(|bytes| format!(", {} behind", ByteSize(bytes))),
    replay_lag.map_or_default(|seconds| format!(", {} replay lag", elapsed(seconds)))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{}{}{}",
    receiver.as_deref().unwrap_or("without a receiver"),
    replay_backlog_bytes.map_or_default(|bytes| format!(", {} waiting", ByteSize(bytes))),
    replay_delay.map_or_default(|seconds| format!(", {} behind", elapsed(seconds)))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Standby {
    pub receiver: Option<String>,
    pub is_disconnected: bool,
    pub replay_backlog_bytes: Option<u64>,
    pub replay_delay: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "slot {name} is {state}{}{}{}{}",
    inactive.map_or_default(|seconds| format!(" for {}", elapsed(seconds))),
    retained_wal_bytes.map_or_default(|bytes| format!(" and keeps {} of WAL", ByteSize(bytes))),
    safe_wal_bytes.map_or_default(|bytes| format!(", {} before it is lost", ByteSize(bytes))),
    invalidation_reason.as_ref().map_or_default(|reason| format!(" ({reason}). Its consumer needs a new copy"))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SlotState {
    Active,
    Synced,
    Inactive,
    Invalid,
}

// --- [DATABASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Checksums {
    pub failures: u64,
    pub databases: Vec<String>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub last_failure: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseSizes {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub databases: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
    pub database: String,
    pub connections: u64,
    pub commits: u64,
    pub rollbacks: u64,
    pub blocks_read: u64,
    pub blocks_hit: u64,
    pub deadlocks: u64,
    pub temp_bytes: u64,
    pub bytes: u64,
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
        _0.blocker.as_ref().map_or_else(|| if _0.has_prepared_blocker { "a prepared transaction" } else { "a session that ended" }.to_owned(), Session::to_string)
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
    const QUERY: &'static str = "select json_build_object('time', statement_timestamp(), 'databases', coalesce(json_objectagg(datname: pg_database_size(oid) absent on null), '{}'))
        from pg_catalog.pg_database where not datistemplate
        and (has_database_privilege(oid, 'CONNECT') or pg_has_role('pg_read_all_stats', 'USAGE') and has_database_privilege(oid, 'CONNECT') is not null)";
}

impl Sample for DatabaseSample {
    const QUERY: &'static str = "select json_build_object(
        'time', statement_timestamp(), 'reset', stats_reset, 'database', datname,
        'connections', greatest(numbackends - 1, 0), 'commits', xact_commit, 'rollbacks', xact_rollback,
        'blocks_read', blks_read, 'blocks_hit', blks_hit, 'deadlocks', deadlocks, 'temp_bytes', temp_bytes,
        'bytes', pg_database_size(datid)) from pg_catalog.pg_stat_database where datname = current_database()";
}

impl ServerSample {
    pub fn clients(&self) -> impl Iterator<Item = &Backends> { self.backends.iter().filter(|backends| backends.kind == "client backend") }

    #[must_use]
    pub fn connections(&self, is_counted: impl Fn(&Backends) -> bool) -> u64 { self.clients().filter(|backends| is_counted(backends)).map(|backends| backends.count).sum() }

    #[must_use]
    pub const fn available_connections(&self) -> u64 { self.max_connections.saturating_sub(self.reserved_connections) }

    pub fn problems(&self) -> impl Iterator<Item = Problem<'_>> {
        chain!(
            self.checksums.iter().filter(|checksums| checksums.failures > 0).map(Problem::DamagedPages),
            self.databases.iter().filter(|(_, activity)| activity.nears_wraparound).map(|(database, activity)| Problem::Wraparound { database, activity }),
            (self.connections(|_| true) >= self.available_connections()).then(|| Problem::NoConnections(self.clients().max_by_key(|backends| backends.count))),
            self.exhausted_roles.iter().map(|(role, &limit)| Problem::NoRoleConnections { role, limit }),
            self.oldest_lock_wait.iter().map(Problem::Blocked),
            self.archives.iter().filter_map(|&ArchiverActivity { last_archive, last_failure, .. }| {
                last_failure.filter(|failure| last_archive.is_none_or(|success| success < *failure)).map(|last_failure| Problem::Archiving { last_failure, last_archive })
            }),
            self.standby.iter().filter(|standby| standby.is_disconnected).map(Problem::Disconnected),
            self.slots
                .iter()
                .filter(|slot| matches!(slot.state, SlotState::Inactive | SlotState::Invalid) || slot.safe_wal_bytes == Some(0))
                .sorted_by_key(|slot| Reverse(slot.retained_wal_bytes))
                .map(Problem::Slot),
        )
    }
}

fn elapsed(seconds: f64) -> impl fmt::Display {
    let unit = match seconds {
        ..1.0 => Unit::Millisecond,
        _ => Unit::Second,
    };
    let length = SignedDuration::try_from_secs_f64(seconds).and_then(|length| length.round(unit)).unwrap_or(SignedDuration::MAX);
    fmt::from_fn(move |out| write!(out, "{length:#}"))
}

impl fmt::Display for ServerSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sessions = if self.has_monitor_privileges {
            format!(
                "{} of {} connections, {} active, {} idle in transaction, {} waiting for a lock",
                self.connections(|_| true),
                self.available_connections(),
                self.connections(|backends| backends.state == "active"),
                self.connections(|backends| backends.state.starts_with("idle in transaction")),
                self.connections(|backends| backends.wait_event_type == "Lock")
            )
        } else {
            "sessions, locks and replication are hidden from a role without pg_read_all_stats".to_owned()
        };
        let role = if self.standby.is_some() { "standby" } else { "primary" };
        writeln!(f, "  PostgreSQL {}.{} {role} at {} · {sessions}", self.version / 10_000, self.version % 10_000, self.time)?;
        chain!(
            self.problems().map(|problem| format!("Problem: {problem}")),
            self.oldest_transaction.iter().map(|session| format!("Oldest transaction: {session}")),
            self.oldest_statement.iter().filter_map(|session| Some(format!("Oldest statement: {}, by {session}", elapsed(session.statement?)))),
            self.prepared.iter().map(|prepared| format!("Prepared transaction: {prepared}")),
            self.standby.iter().map(|standby| format!("Replay: {standby}")),
            self.senders.iter().map(|sender| format!("Standby or subscriber: {sender}")),
            self.maintenance.iter().dedup_with_count().map(|(running, command)| format!("Maintenance: {running} {command}")),
            (!self.pending_restart.is_empty()).then(|| format!("Settings awaiting a restart: {}", self.pending_restart.iter().format(", "))),
        )
        .try_for_each(|line| writeln!(f, "  {line}"))
    }
}

impl fmt::Display for DatabaseSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.databases.iter().sorted_by_key(|(_, bytes)| Reverse(**bytes)).try_for_each(|(database, bytes)| writeln!(f, "  Database {database}: {}", ByteSize(*bytes)))
    }
}
