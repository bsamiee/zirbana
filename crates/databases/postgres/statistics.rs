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

macro_rules! statuses {
    ($($status:ident { $($variant:ident = $text:literal),+ $(,)? })+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::IntoStaticStr, strum::VariantNames)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        pub enum $status {
            $(
                #[serde(rename = $text)]
                #[strum(serialize = $text)]
                $variant,
            )+
            #[serde(other, rename = "unknown")]
            #[strum(serialize = "unknown")]
            Unknown,
        }
    )+};
}

statuses! {
    SessionState {
        Starting = "starting",
        Active = "active",
        Idle = "idle",
        IdleInTransaction = "idle in transaction",
        IdleInTransactionAborted = "idle in transaction (aborted)",
        FastpathFunctionCall = "fastpath function call",
        Disabled = "disabled",
    }
    WaitEventType {
        Activity = "Activity",
        Buffer = "Buffer",
        Client = "Client",
        Extension = "Extension",
        Io = "IO",
        Ipc = "IPC",
        Lock = "Lock",
        LwLock = "LWLock",
        Timeout = "Timeout",
    }
    WalSenderState { Startup = "startup", Backup = "backup", Catchup = "catchup", Streaming = "streaming", Stopping = "stopping" }
    SyncState { Async = "async", Potential = "potential", Sync = "sync", Quorum = "quorum" }
    WalReceiverStatus {
        Starting = "starting",
        Connecting = "connecting",
        Streaming = "streaming",
        Waiting = "waiting",
        Restarting = "restarting",
        Stopping = "stopping",
        Stopped = "stopped",
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct Seconds(pub f64);

impl fmt::Display for Seconds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unit = match self.0 {
            ..1.0 => Unit::Millisecond,
            _ => Unit::Second,
        };
        let duration = SignedDuration::try_from_secs_f64(self.0).and_then(|duration| duration.round(unit)).unwrap_or(SignedDuration::MAX);
        write!(f, "{duration:#}")
    }
}

pub trait Sample: DeserializeOwned + Send + Unpin + 'static {
    const QUERY: &'static str;

    fn observe(connection: &mut PgConnection) -> impl Future<Output = Result<Self, PostgresError>> + Send {
        sqlx::query_scalar(Self::QUERY).fetch_one(connection).map_ok(|Json(sample)| sample).err_into()
    }
}

// --- [SESSIONS]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Oldest {
    pub transaction: Option<Session>,
    pub statement: Option<Session>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum BackendType {
    #[serde(rename = "client backend")]
    #[display("client backend")]
    Client,
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackendStatus {
    pub backend_type: BackendType,
    pub state: SessionState,
    pub wait_event_type: Option<WaitEventType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackendCount {
    pub database: String,
    pub role: Option<String>,
    pub status: Option<BackendStatus>,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{} {pid}{}{}{}{}{}",
    status.as_ref().map_or_else(|| "session".to_owned(), |status| status.backend_type.to_string()),
    role.as_ref().map_or_default(|role| format!(" of {role}")),
    database.as_ref().map_or_default(|database| format!(" on {database}")),
    application.as_ref().map_or_default(|application| format!(" ({application})")),
    status.as_ref().map_or_default(|status| format!(", {}", status.state)),
    transaction_duration.map_or_default(|duration| format!(" with a transaction open for {duration}"))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Session {
    pub pid: u32,
    pub database: Option<String>,
    pub role: Option<String>,
    pub application: Option<String>,
    pub status: Option<BackendStatus>,
    pub transaction_duration: Option<Seconds>,
    pub statement_duration: Option<Seconds>,
}

impl Session {
    pub(crate) async fn read(connection: &mut PgConnection, pids: &[i32]) -> Result<Vec<Self>, sqlx::Error> {
        const SESSIONS: &str = concat!(
            include_str!("statistics/sessions.sql"),
            "select to_jsonb(session) from session where pid = any($1)
             union all select jsonb_build_object('pid', 0, 'status', jsonb_build_object('backend_type', 'prepared transaction', 'state', 'unknown')) where 0 = any($1)"
        );
        let sessions = sqlx::query_scalar::<_, Json<Self>>(SESSIONS).bind(pids).fetch_all(connection).await?;
        Ok(sessions.into_iter().map(|Json(session)| session).collect())
    }

    pub(crate) async fn oldest_holder(connection: &mut PgConnection, table: &str, modes: &[&str]) -> Result<Option<Self>, sqlx::Error> {
        const OLDEST: &str = "
            select coalesce(array_agg(pid), '{}') from (
                select coalesce(held.pid, 0) as pid from pg_catalog.pg_locks held join pg_catalog.pg_database d on d.oid = held.database and d.datname = current_database()
                left join pg_catalog.pg_stat_activity session on session.pid = held.pid
                where held.relation = $1::regclass and held.granted and held.mode = any($2) and held.pid is distinct from pg_backend_pid() order by session.xact_start nulls first limit 1) oldest";
        let pids = sqlx::query_scalar::<_, Vec<i32>>(OLDEST).bind(table).bind(modes).fetch_one(&mut *connection).await?;
        Ok(Self::read(connection, &pids).await?.into_iter().next())
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display("A lock has been awaited for {duration}, held by {}", match (blocker, has_prepared_blocker) {
    (Some(session), _) => session.to_string(),
    (None, true) => "a prepared transaction".to_owned(),
    (None, false) => "a session that ended".to_owned(),
})]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockWait {
    pub duration: Seconds,
    pub blockers: u64,
    pub has_prepared_blocker: bool,
    pub blocker: Option<Session>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display("{}{}", application.as_deref().unwrap_or("unknown"), status.as_ref().map_or_default(|status| format!(" at {status}")))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WalSender {
    pub pid: u32,
    pub application: Option<String>,
    pub status: Option<WalSenderStatus>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{client}, {state}, {sync_state}{}{}",
    replay_lag_bytes.map_or_default(|bytes| format!(", {} behind", ByteSize(bytes))),
    replay_lag.map_or_default(|lag| format!(", {lag} replay lag"))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WalSenderStatus {
    pub client: String,
    pub state: WalSenderState,
    pub sync_state: SyncState,
    pub write_lag: Option<Seconds>,
    pub flush_lag: Option<Seconds>,
    pub replay_lag: Option<Seconds>,
    pub replay_lag_bytes: Option<u64>,
}

// --- [REPLICATION]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{}{}{}{}",
    receiver.map_or("without a receiver", Into::into),
    is_paused.then_some(", paused").unwrap_or_default(),
    replay_backlog_bytes.map_or_default(|bytes| format!(", {} waiting", ByteSize(bytes))),
    replay_delay.map_or_default(|delay| format!(", {delay} behind"))
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Standby {
    pub receiver: Option<WalReceiverStatus>,
    pub is_disconnected: bool,
    pub is_paused: bool,
    pub replay_backlog_bytes: Option<u64>,
    pub replay_delay: Option<Seconds>,
}

impl Standby {
    #[must_use]
    pub const fn is_replaying(&self) -> bool { !self.is_disconnected && !self.is_paused }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display, strum::IntoStaticStr, strum::VariantNames)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SlotState {
    Active,
    Synced,
    Inactive,
    #[display("invalid ({_0})")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "slot {name} is {state}{}{}{}{}",
    inactive_duration.map_or_default(|duration| format!(" for {duration}")),
    retained_wal_bytes.map_or_default(|bytes| format!(" and keeps {} of WAL", ByteSize(bytes))),
    safe_wal_bytes.map_or_default(|bytes| format!(", {} before it is lost", ByteSize(bytes))),
    matches!(state, SlotState::Invalid(_)).then_some(". Its consumer needs a new copy").unwrap_or_default()
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReplicationSlot {
    pub name: String,
    pub state: SlotState,
    pub inactive_duration: Option<Seconds>,
    pub retained_wal_bytes: Option<u64>,
    pub safe_wal_bytes: Option<u64>,
}

// --- [DATABASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseCounters {
    pub commits: u64,
    pub rollbacks: u64,
    pub blocks_read: u64,
    pub blocks_hit: u64,
    pub deadlocks: u64,
    pub temp_bytes: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseActivity {
    #[serde(flatten)]
    pub counters: DatabaseCounters,
    pub transaction_age: u64,
    pub multixact_age: u64,
    pub nears_wraparound: bool,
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

impl Sample for DatabaseSizes {
    const QUERY: &'static str = "select json_object('time': statement_timestamp(), 'databases': coalesce(json_objectagg(datname: pg_database_size(oid) absent on null), '{}'))
        from pg_catalog.pg_database where not datistemplate
        and (has_database_privilege(oid, 'CONNECT') or pg_has_role('pg_read_all_stats', 'USAGE') and has_database_privilege(oid, 'CONNECT') is not null)";
}

impl fmt::Display for DatabaseSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.databases.iter().sorted_by_key(|(_, bytes)| Reverse(**bytes)).try_for_each(|(database, bytes)| writeln!(f, "  Database {database}: {}", ByteSize(*bytes)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub database: String,
    pub connections: u64,
    pub bytes: u64,
    #[serde(flatten)]
    pub counters: DatabaseCounters,
}

impl Sample for DatabaseSample {
    const QUERY: &'static str = "select json_object(
        'time': statement_timestamp(), 'database': datname, 'connections': greatest(numbackends - 1, 0), 'bytes': pg_database_size(datid),
        'commits': xact_commit, 'rollbacks': xact_rollback, 'blocks_read': blks_read, 'blocks_hit': blks_hit, 'deadlocks': deadlocks, 'temp_bytes': temp_bytes, 'reset': stats_reset)
        from pg_catalog.pg_stat_database where datname = current_database()";
}

// --- [SERVER]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[display("`{name}` on {database} for {duration}")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PreparedTransaction {
    pub name: String,
    pub database: String,
    pub duration: Seconds,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockActivity {
    pub waits: u64,
    pub wait_duration: Seconds,
    pub fastpath_exceeded: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
    pub reset: Option<Timestamp>,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display(
    "{}, {}",
    last_failure.map_or_else(|| "never failed".to_owned(), |time| format!("last failed at {time}")),
    last_archive.map_or_else(|| "never succeeded".to_owned(), |time| format!("last succeeded at {time}"))
)]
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

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub version: u32,
    pub max_connections: u64,
    pub reserved_connections: u64,
    pub backends: Vec<BackendCount>,
    pub exhausted_roles: BTreeMap<String, u64>,
    pub oldest: Option<Oldest>,
    pub oldest_lock_wait: Option<LockWait>,
    pub prepared_transactions: Vec<PreparedTransaction>,
    pub wal_senders: Vec<WalSender>,
    pub standby: Option<Standby>,
    pub replication_slots: Vec<ReplicationSlot>,
    pub maintenance: Vec<String>,
    pub pending_restart: Vec<String>,
    pub databases: BTreeMap<String, DatabaseActivity>,
    pub checksums: Option<Checksums>,
    pub locks: BTreeMap<String, LockActivity>,
    pub checkpoints: Checkpoints,
    pub wal: WalActivity,
    pub archiver: Option<ArchiverActivity>,
}

impl Sample for ServerSample {
    const QUERY: &'static str = concat!(include_str!("statistics/sessions.sql"), include_str!("statistics.sql"));
}

impl ServerSample {
    pub fn clients(&self) -> impl Iterator<Item = (&BackendCount, &BackendStatus)> {
        self.backends.iter().filter_map(|backend| backend.status.as_ref().filter(|status| status.backend_type == BackendType::Client).map(|status| (backend, status)))
    }

    #[must_use]
    pub fn connections(&self, matches: impl Fn(&BackendStatus) -> bool) -> u64 { self.clients().filter(|(_, status)| matches(status)).map(|(client, _)| client.count).sum() }

    #[must_use]
    pub const fn available_connections(&self) -> u64 { self.max_connections.saturating_sub(self.reserved_connections) }

    pub fn problems(&self) -> impl Iterator<Item = Problem<'_>> {
        let is_full = self.connections(|_| true) >= self.available_connections();
        chain!(
            self.checksums.iter().filter(|checksums| checksums.failures > 0).map(Problem::DamagedPages),
            self.databases.iter().filter(|(_, activity)| activity.nears_wraparound).map(|(database, activity)| Problem::Wraparound { database, activity }),
            self.clients().max_by_key(|(client, _)| client.count).filter(|_| is_full).map(|(client, status)| Problem::ConnectionLimit { client, state: status.state }),
            self.exhausted_roles.iter().map(|(role, &limit)| Problem::RoleConnectionLimit { role, limit }),
            self.oldest_lock_wait.iter().map(Problem::LockWait),
            self.archiver.iter().filter(|archiver| archiver.last_failure > archiver.last_archive).map(Problem::Archiver),
            self.standby.iter().filter(|standby| !standby.is_replaying()).map(Problem::Standby),
            self.replication_slots
                .iter()
                .filter(|slot| matches!(slot.state, SlotState::Inactive | SlotState::Invalid(_)) || slot.safe_wal_bytes == Some(0))
                .sorted_by_key(|slot| Reverse(slot.retained_wal_bytes))
                .map(Problem::ReplicationSlot),
        )
    }
}

impl fmt::Display for ServerSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = self.standby.as_ref().map_or("primary", |_| "standby");
        write!(f, "  PostgreSQL {}.{} {role} at {} · ", self.version / 10_000, self.version % 10_000, self.time)?;
        let backends = |is_counted: fn(&&BackendCount) -> bool| self.backends.iter().filter(is_counted).map(|backend| backend.count).sum::<u64>();
        match &self.oldest {
            None => writeln!(f, "{} backends, {} of them with a state hidden from a role without pg_read_all_stats", backends(|_| true), backends(|backend| backend.status.is_none()))?,
            Some(_) => writeln!(
                f,
                "{} of {} connections, {} active, {} idle in transaction, {} waiting for a lock",
                self.connections(|_| true),
                self.available_connections(),
                self.connections(|status| status.state == SessionState::Active),
                self.connections(|status| matches!(status.state, SessionState::IdleInTransaction | SessionState::IdleInTransactionAborted)),
                self.connections(|status| status.wait_event_type == Some(WaitEventType::Lock))
            )?,
        }
        let oldest = self.oldest.iter().flat_map(|Oldest { transaction, statement }| {
            chain!(
                transaction.iter().map(|session| format!("Oldest transaction: {session}")),
                statement.iter().filter_map(|session| Some(format!("Oldest statement: {}, by {session}", session.statement_duration?))),
            )
        });
        chain!(
            self.problems().map(|problem| format!("Problem: {problem}")),
            oldest,
            self.prepared_transactions.iter().map(|transaction| format!("Prepared transaction: {transaction}")),
            self.standby.iter().filter(|standby| standby.is_replaying()).map(|standby| format!("Standby: {standby}")),
            self.wal_senders.iter().map(|sender| format!("Standby or subscriber: {sender}")),
            self.maintenance.iter().dedup_with_count().map(|(count, command)| format!("Maintenance: {count} {command}")),
            (!self.pending_restart.is_empty()).then(|| format!("Settings awaiting a restart: {}", self.pending_restart.iter().format(", "))),
        )
        .try_for_each(|line| writeln!(f, "  {line}"))
    }
}

// --- [PROBLEMS]

#[derive(Debug, Clone, Copy, PartialEq, derive_more::Display)]
pub enum Problem<'sample> {
    #[display("{} checksum failures in {}. Its storage returns damaged pages", _0.failures, _0.databases.iter().format(", "))]
    DamagedPages(&'sample Checksums),
    #[display("Database {database} stops accepting writes near 2 billion transactions, and is {} transactions and {} multixacts behind. Vacuum it", activity.transaction_age, activity.multixact_age)]
    Wraparound {
        database: &'sample str,
        activity: &'sample DatabaseActivity,
    },
    #[display("New connections are refused. {} of {} are {state}", client.count, client.role.as_deref().unwrap_or("unknown"))]
    ConnectionLimit {
        client: &'sample BackendCount,
        state: SessionState,
    },
    #[display("New connections of role {role} are refused beyond its limit of {limit}")]
    RoleConnectionLimit {
        role: &'sample str,
        limit: u64,
    },
    LockWait(&'sample LockWait),
    #[display("WAL archiving {_0}")]
    Archiver(&'sample ArchiverActivity),
    #[display("Standby {_0}")]
    Standby(&'sample Standby),
    #[display("Replication {_0}")]
    ReplicationSlot(&'sample ReplicationSlot),
}
