use core::{num::NonZero, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor, PgPool, Row, SqlSafeStr, SqlStr, Transaction, types::Json};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_postgres::roles::privileges::{Routines, SchemaGrant, SequencePrivilege, TablePrivilege};
use zirbana_postgres::schema::installation::{Privileges, SchemaChange, SchemaObjects};
use zirbana_postgres::{PostgresError, installation::MAX_IDENTIFIER_LENGTH};

use super::{REQUEST_LIMIT, ask, with_connection};
use crate::errors::{ErrorCode, JobsError};
use crate::schedule::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, derive_more::Debug, derive_more::Display)]
#[display("{name}")]
pub struct Schema {
    name: Cow<'static, str>,
    #[debug(skip)]
    declaration: Cow<'static, str>,
    #[debug(skip)]
    rows: Cow<'static, str>,
}

impl Schema {
    pub const OLDEST_MAJOR: NonZero<u16> = NonZero::new(19).unwrap();

    pub const WORKER: SchemaGrant<'static> = SchemaGrant {
        tables: &[TablePrivilege::Select, TablePrivilege::Insert, TablePrivilege::Update, TablePrivilege::Delete],
        sequences: &[SequencePrivilege::Usage, SequencePrivilege::Select, SequencePrivilege::Update],
        routines: Routines::All,
    };

    pub const PRODUCER: SchemaGrant<'static> = SchemaGrant { tables: &[], sequences: &[], routines: Routines::Named(&["send", "send_batch", "signal"]) };

    pub fn new(name: &str) -> Option<Self> {
        let is_identifier = (1..=MAX_IDENTIFIER_LENGTH).contains(&name.len()) && !name.starts_with("pg_") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        is_identifier.then(|| Self::named(name.to_owned().into()))
    }

    fn named(name: Cow<'static, str>) -> Self {
        const DECLARATION: &str = concat!(
            include_str!("schema/installation.sql"),
            include_str!("schema/queues.sql"),
            include_str!("schema/jobs.sql"),
            include_str!("schema/workers.sql"),
            include_str!("schema/workflows.sql"),
            include_str!("schema/streams.sql"),
            include_str!("schema/leases.sql"),
            include_str!("schema/dead_letters.sql"),
            include_str!("schema/outbox.sql"),
            include_str!("schema/sending.sql"),
            include_str!("schema/contents.sql"),
            include_str!("schema/retention.sql"),
            include_str!("schema/moves.sql"),
            include_str!("schema/statistics.sql"),
            include_str!("schema/copies.sql"),
        );
        let [declaration, rows] = [DECLARATION, "insert into jobs.installation default values on conflict (one) do nothing"].map(|text| qualify(&name, text));
        Self { name, declaration, rows }
    }

    pub fn objects(&self) -> SchemaObjects<'_> {
        let Self { name, declaration, rows } = self;
        SchemaObjects { name, declaration, rows, privileges: Privileges::WithheldRoutines, .. }
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, JobsError> { self.objects().install(connection).await.map_err(self.failed()) }

    pub async fn reconcile(&self, connection: &mut PgConnection, owner: Option<&str>) -> Result<SchemaChange, JobsError> {
        SchemaObjects { owner, ..self.objects() }.reconcile(connection).await.map_err(self.failed())
    }

    pub async fn installed(&self, connection: &mut PgConnection) -> Result<Installed, JobsError> { self.read(connection, async |connection| self.installation(connection, None).await).await }

    pub async fn declare(&self, connection: &mut PgConnection, owner: Option<&str>, queues: &[QueueDefinition]) -> Result<BTreeMap<String, StoredQueue>, JobsError> {
        Box::pin(self.reconcile(&mut *connection, owner)).await?;
        Ok(ask!(self, connection, "jobs.declare_queues($1)", Json(queues)))
    }

    pub fn fork_statement(&self, history: History) -> String {
        let statement = qualify(
            &self.name,
            "do $fork$ begin
                if to_regclass('jobs.installation') is null then
                    set local fork.discarded = '{}';
                elsif to_regprocedure('jobs.fork(jobs.history)') is null then
                    raise exception 'job schema % comes from a release that cannot fork a copy. Upgrade the copy first', split_part('jobs.installation', '.', 1) using errcode = '0A000';
                else
                    perform set_config('fork.discarded', jobs.fork('$history')::text, true);
                end if;
            end $fork$;
            select current_setting('fork.discarded')::json",
        );
        statement.replace("$history", &history.to_string())
    }

    pub async fn fork(&self, transaction: &mut Transaction<'_, sqlx::Postgres>, history: History) -> Result<BTreeMap<String, Discarded>, JobsError> {
        let answer = sqlx::raw_sql(AssertSqlSafe(self.fork_statement(history))).fetch_one(&mut **transaction).await?;
        let Json(discarded) = answer.try_get(0)?;
        Ok(discarded)
    }

    pub async fn identity(&self, executor: impl PgExecutor<'_>) -> Result<Uuid, JobsError> { Ok(ask!(self, executor, "(SELECT origin FROM jobs.installation)")) }

    pub async fn record_recoverable_since(&self, connection: &mut PgConnection, since: Option<Timestamp>) -> Result<bool, JobsError> {
        let is_current = match self.objects().is_current(&mut *connection).await {
            Err(PostgresError::UnmanagedSchema { .. }) => false,
            observed => observed.map_err(self.failed())? == Some(true),
        };
        if is_current {
            let IgnoredAny = ask!(self, connection, "jobs.record_recoverable_since($1)", since.map(jiff_sqlx::Timestamp::from));
        }
        Ok(is_current)
    }

    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> { Ok(Duration::from_micros(ask!(self, executor, "jobs.microseconds(jobs.maintain())"))) }

    pub async fn hold_deliveries(&self, transaction: &mut Transaction<'_, sqlx::Postgres>) -> Result<(), JobsError> {
        let hold = "do $hold$ begin
            if to_regclass('jobs.inbox_position') is not null then
                lock table jobs.inbox_position in share mode;
            end if;
        end $hold$";
        Ok(sqlx::raw_sql(self.sql(hold)).execute(&mut **transaction).await.map(drop)?)
    }

    pub async fn define(&self, executor: impl PgExecutor<'_>, queue: &QueueDefinition<impl Serialize + Sync>) -> Result<(), JobsError> {
        let IgnoredAny = ask!(self, executor, "jobs.define_queue($1)", Json(queue));
        Ok(())
    }

    pub(super) async fn installation(&self, connection: &mut PgConnection, queue: Option<&str>) -> Result<Installation, JobsError> {
        Ok(ask!(self, connection, "(SELECT json_build_object('origin', i.origin, 'runs_schedules', i.schedules_from < 'infinity', 'queues', jobs.queues($1)) FROM jobs.installation i)", queue))
    }

    pub(super) async fn read<T>(&self, connection: &mut PgConnection, question: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Result<Installed<T>, JobsError> {
        match self.objects().is_current(&mut *connection).await {
            Ok(None) => Ok(Installed::Absent),
            Err(PostgresError::UnmanagedSchema { .. }) => Ok(Installed::Foreign),
            Ok(Some(true)) => question(connection).await.map(Installed::Current),
            Ok(Some(false)) => match undone(connection, &question).await {
                Ok(answer) => Ok(Installed::Behind(answer)),
                Err(_) => {
                    let upgraded = async |connection: &mut PgConnection| {
                        let owner = sqlx::query_scalar::<_, String>("SELECT pg_get_userbyid(nspowner)::text FROM pg_catalog.pg_namespace WHERE nspname = $1");
                        let owner = owner.bind(&*self.name).fetch_one(&mut *connection).await?;
                        self.reconcile(connection, Some(&owner)).await?;
                        question(connection).await
                    };
                    undone(connection, upgraded).await.map(Installed::Behind)
                }
            },
            Err(source) => Err(self.failed()(source)),
        }
    }

    pub(super) fn failed(&self) -> impl Fn(PostgresError) -> JobsError {
        |source| JobsError::Schema { schema: self.to_string(), code: source.query().map_or(ErrorCode::Refused, ErrorCode::from), kind: source.kind(), source: Arc::new(source) }
    }

    pub(super) async fn keep_maintained(&self, pool: &PgPool) -> ! {
        loop {
            let maintained = with_connection(pool, REQUEST_LIMIT, async |connection| self.maintain(connection).await).await;
            sleep(maintained.unwrap_or(REQUEST_LIMIT)).await;
        }
    }

    pub(super) fn sql(&self, text: &'static str) -> SqlStr { AssertSqlSafe(qualify(&self.name, text)).into_sql_str() }
    pub(super) fn relation(&self, name: &str) -> String { format!("\"{self}\".{name}") }
}

impl Default for Schema {
    fn default() -> Self { Self::named("jobs".into()) }
}

#[expect(unevaluated_default_field_value, reason = "Both defaults are empty for every location")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDefinition<Location = QueueLocation> {
    pub name: String,
    pub address: Option<String> = None,
    pub senders: Vec<String> = Vec::new(),
    #[serde(flatten)]
    pub location: Location,
}

impl QueueDefinition {
    pub const fn storage(&self) -> Option<&QueueStorage> {
        match &self.location {
            QueueLocation::Local(storage) => Some(storage),
            QueueLocation::Remote { .. } => None,
        }
    }

    pub const fn is_stream(&self) -> bool {
        match &self.location {
            QueueLocation::Local(storage) => storage.stream.is_some(),
            QueueLocation::Remote { is_stream, .. } => *is_stream,
        }
    }

    pub fn destination(&self) -> Option<&str> {
        match &self.location {
            QueueLocation::Local(_) => None,
            QueueLocation::Remote { destination, .. } => destination.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QueueLocation {
    Remote { destination: Option<String>, receiver: Option<Receiver>, is_stream: bool },
    Local(QueueStorage),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receiver {
    pub origin: Uuid,
    pub former: Vec<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueueStorage {
    pub retention: PositiveDuration = PositiveDuration::week(),
    pub stream: Option<StreamStorage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamStorage {
    pub partition_size: NonZero<u32> = const { NonZero::new(200_000).unwrap() },
    pub max_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StoredQueue {
    #[serde(flatten)]
    pub definition: QueueDefinition,
    pub stage: Stage,
    pub former: BTreeMap<Uuid, Uuid>,
    pub route: Uuid,
    pub is_retired: bool,
    pub contents: BTreeSet<Contents>,
}

impl StoredQueue {
    pub const fn is_stored(&self) -> bool { self.definition.storage().is_some() }
    pub const fn is_moving(&self) -> bool { !matches!(self.stage, Stage::Serving | Stage::Sending(_)) }
    pub const fn receiver(&self) -> Option<Uuid> { if let Stage::Sending(receiver) = self.stage { receiver } else { None } }
    pub fn holds(&self, contents: Contents) -> bool { self.contents.contains(&contents) }
    pub fn is_publishing(&self) -> bool { !self.is_stored() && (!self.is_retired || self.holds(Contents::Undelivered)) }
    pub fn needs_worker(&self) -> bool { self.holds(Contents::Work) || !self.is_retired && self.is_stored() }
    pub fn is_drained(&self) -> bool { self.is_retired && !self.holds(Contents::Records) && !self.holds(Contents::Expiring) }

    pub(super) const fn has_contents(&self) -> bool { !matches!(self.stage, Stage::Sending(_) | Stage::Reserved(_)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Sending(Option<Uuid>),
    Reserved(Uuid),
    Frozen(Uuid),
    Closing(Uuid),
    Serving,
    Arrived(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Contents {
    Work,
    Expiring,
    Records,
    Schedules,
    Undelivered,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Installation {
    pub origin: Uuid,
    pub runs_schedules: bool = true,
    pub queues: BTreeMap<String, StoredQueue>,
}

impl Installation {
    pub fn receiver(&self, queue: &str) -> Receiver { Receiver { origin: self.origin, former: self.queues.get(queue).map_or_default(|stored| stored.former.keys().copied().collect()) } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed<T = Installation> {
    Absent,
    Foreign,
    Behind(T),
    Current(T),
}

impl<T> Installed<T> {
    pub const fn contents(&self) -> Option<&T> {
        match self {
            Self::Absent | Self::Foreign => None,
            Self::Behind(contents) | Self::Current(contents) => Some(contents),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum History {
    Keep,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Discarded {
    pub jobs: u64,
    pub dead_letters: u64,
    pub messages: u64,
    pub records: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn qualify(name: &str, text: &'static str) -> Cow<'static, str> {
    let is_inside_name = |before: &str| before.ends_with(|last: char| last.is_ascii_alphanumeric() || last == '_');
    let renamed = |part: &str| match part.strip_suffix("jobs.") {
        Some(before) if !is_inside_name(before) => format!("{before}\"{name}\"."),
        Some(_) | None => part.to_owned(),
    };
    if name == "jobs" { Cow::Borrowed(text) } else { Cow::Owned(text.split_inclusive("jobs.").map(renamed).collect()) }
}

async fn undone<T>(connection: &mut PgConnection, question: impl AsyncFnOnce(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, JobsError> {
    let mut transaction = connection.begin().await?;
    let answer = question(&mut transaction).await;
    let rollback = transaction.rollback().await.map_err(JobsError::from);
    answer.and_then(|answer| rollback.map(|()| answer))
}
