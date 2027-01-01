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
use zirbana_telemetry::metrics::Measurement;

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Sample: DeserializeOwned + Send + Unpin + 'static {
    const QUERY: &'static str;

    fn observe(connection: &mut PgConnection) -> impl Future<Output = Result<Self, PostgresError>> + Send {
        sqlx::query_scalar(Self::QUERY).fetch_one(connection).map_ok(|Json(sample)| sample).err_into()
    }
}

macro_rules! statuses {
    ($($status:ident { $($variant:ident = $text:literal),+ $(,)? })+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::IntoStaticStr)]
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
        const SESSIONS: &str = concat!("select to_jsonb(session) from (", include_str!("statistics/sessions.sql"), ") session where pid = any($1)");
        let sessions = sqlx::query_scalar::<_, Json<Self>>(SESSIONS).bind(pids).fetch_all(connection).await?;
        Ok(sessions.into_iter().map(|Json(session)| session).collect())
    }

    pub(crate) async fn oldest_holder(connection: &mut PgConnection, table: &str, modes: &[&str]) -> Result<Option<Self>, sqlx::Error> {
        const OLDEST: &str = concat!(
            "select to_jsonb(session) from (",
            include_str!("statistics/sessions.sql"),
            ") session join pg_catalog.pg_locks held on session.pid = coalesce(held.pid, 0)
            where held.database = (select oid from pg_catalog.pg_database where datname = current_database()) and held.relation = $1::regclass and held.granted and held.mode = any($2)
              and held.pid is distinct from pg_backend_pid() order by transaction_duration desc nulls first limit 1"
        );
        let holder = sqlx::query_scalar::<_, Json<Self>>(OLDEST).bind(table).bind(modes).fetch_optional(connection).await?;
        Ok(holder.map(|Json(session)| session))
    }
}

// --- [REPLICATION]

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
    pub replay_lag: Option<Seconds>,
    pub replay_lag_bytes: Option<u64>,
}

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
    pub is_paused: bool,
    pub replay_backlog_bytes: Option<u64>,
    pub replay_delay: Option<Seconds>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SlotState {
    Active,
    Synced,
    Inactive,
    #[display("invalid ({_0})")]
    Invalid(String),
}

// --- [DATABASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub readings: Vec<Measurement>,
}

impl Sample for DatabaseSample {
    const QUERY: &'static str = concat!(
        "select json_object('time': statement_timestamp(), 'readings': array(select row_to_json(reading) from (select * from (",
        include_str!("statistics/databases.sql"),
        ") reading where attributes ->> 'db.namespace' = current_database()
            union all select null, jsonb_build_object('db.namespace', current_database()), 'postgresql.db_size', 'By', 'up_down_counter', pg_database_size(current_database())) reading))"
    );
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Deref)]
#[serde(transparent)]
pub struct DatabaseSizes(DatabaseSample);

impl Sample for DatabaseSizes {
    const QUERY: &'static str = "select json_object('time': statement_timestamp(), 'readings': array(
        select json_object('name': 'postgresql.db_size', 'unit': 'By', 'instrument': 'up_down_counter', 'value': bytes, 'attributes': json_object('db.namespace': datname))
        from pg_catalog.pg_database cross join lateral pg_database_size(oid) bytes where not datistemplate and bytes is not null
        and (has_database_privilege(oid, 'CONNECT') or pg_has_role('pg_read_all_stats', 'USAGE') and has_database_privilege(oid, 'CONNECT') is not null) order by bytes desc))";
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

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ServerSample {
    #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
    pub time: Timestamp,
    pub version: u32,
    pub available_connections: u64,
    pub backends: Vec<BackendCount>,
    pub oldest: Option<Oldest>,
    pub prepared_transactions: Vec<PreparedTransaction>,
    pub wal_senders: Vec<WalSender>,
    pub standby: Option<Standby>,
    pub maintenance: BTreeMap<String, u64>,
    pub pending_restart: Vec<String>,
    pub problems: Vec<Problem>,
    pub readings: Vec<Measurement>,
}

impl Sample for ServerSample {
    const QUERY: &'static str = concat!(
        "with session as materialized (",
        include_str!("statistics/sessions.sql"),
        "), database_reading as (",
        include_str!("statistics/databases.sql"),
        ") select * from (",
        include_str!("statistics.sql"),
        ") sample"
    );
}

impl fmt::Display for ServerSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = self.standby.as_ref().map_or("primary", |_| "standby");
        write!(f, "  PostgreSQL {}.{} {role} at {} · ", self.version / 10_000, self.version % 10_000, self.time)?;
        let backends = |is_counted: &dyn Fn(Option<&BackendStatus>) -> bool| self.backends.iter().filter(|backend| is_counted(backend.status.as_ref())).map(|backend| backend.count).sum::<u64>();
        let clients = |matches: fn(&BackendStatus) -> bool| backends(&|status| status.is_some_and(|status| status.backend_type == BackendType::Client && matches(status)));
        match &self.oldest {
            None => writeln!(f, "{} backends, {} of them with a state hidden from a role without pg_read_all_stats", backends(&|_| true), backends(&|status| status.is_none()))?,
            Some(_) => writeln!(
                f,
                "{} of {} connections, {} active, {} idle in transaction, {} waiting for a lock",
                clients(|_| true),
                self.available_connections,
                clients(|status| status.state == SessionState::Active),
                clients(|status| matches!(status.state, SessionState::IdleInTransaction | SessionState::IdleInTransactionAborted)),
                clients(|status| status.wait_event_type == Some(WaitEventType::Lock))
            )?,
        }
        let oldest = self.oldest.iter().flat_map(|Oldest { transaction, statement }| {
            chain!(
                transaction.iter().map(|session| format!("Oldest transaction: {session}")),
                statement.iter().filter_map(|session| Some(format!("Oldest statement: {}, by {session}", session.statement_duration?))),
            )
        });
        chain!(
            self.problems.iter().map(|problem| format!("Problem: {problem}")),
            oldest,
            self.prepared_transactions.iter().map(|transaction| format!("Prepared transaction: {transaction}")),
            self.standby.iter().map(|standby| format!("Standby: {standby}")),
            self.wal_senders.iter().map(|sender| format!("Standby or subscriber: {sender}")),
            self.maintenance.iter().map(|(command, count)| format!("Maintenance: {count} {command}")),
            (!self.pending_restart.is_empty()).then(|| format!("Settings awaiting a restart: {}", self.pending_restart.iter().format(", "))),
        )
        .try_for_each(|line| writeln!(f, "  {line}"))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    #[display("{failures} checksum failures in {}. Its storage returns damaged pages", databases.iter().format(", "))]
    DamagedPages { failures: u64, databases: Vec<String> },
    #[display("Database {database} stops accepting writes near 2 billion transactions, and is {transaction_age} transactions and {multixact_age} multixacts behind. Vacuum it")]
    Wraparound { database: String, transaction_age: u64, multixact_age: u64 },
    #[display("New connections are refused. {count} of {} are {state}", role.as_deref().unwrap_or("unknown"))]
    ConnectionLimit { role: Option<String>, state: SessionState, count: u64 },
    #[display("New connections of role {role} are refused beyond its limit of {limit}")]
    RoleConnectionLimit { role: String, limit: u64 },
    #[display("A lock has been awaited for {duration}, held by {}", blocker.as_ref().map_or_else(|| "a session that ended".to_owned(), Session::to_string))]
    LockWait { duration: Seconds, blockers: u64, blocker: Option<Session> },
    #[display("WAL archiving last failed at {failed}, {}", succeeded.map_or_else(|| "never succeeded".to_owned(), |time| format!("last succeeded at {time}")))]
    Archiving {
        #[cfg_attr(feature = "schema", schemars(with = "String", extend("format" = "date-time")))]
        failed: Timestamp,
        #[cfg_attr(feature = "schema", schemars(with = "Option<String>", extend("format" = "date-time")))]
        succeeded: Option<Timestamp>,
    },
    #[display("Its replay {}", if *is_paused { "is paused" } else { "gets nothing from the writer" })]
    Replay { is_paused: bool },
    #[display(
        "Replication slot {name} is {state}{}{}{}{}",
        inactive_duration.map_or_default(|duration| format!(" for {duration}")),
        retained_wal_bytes.map_or_default(|bytes| format!(" and keeps {} of WAL", ByteSize(bytes))),
        safe_wal_bytes.map_or_default(|bytes| format!(", {} before it is lost", ByteSize(bytes))),
        matches!(state, SlotState::Invalid(_)).then_some(". Its consumer needs a new copy").unwrap_or_default()
    )]
    ReplicationSlot { name: String, state: SlotState, inactive_duration: Option<Seconds>, retained_wal_bytes: Option<u64>, safe_wal_bytes: Option<u64> },
}
