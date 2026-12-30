use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor, Row, SqlSafeStr, SqlStr, Transaction, types::Json};
use uuid::Uuid;
use zirbana_postgres::roles::privileges::{Routines, SchemaGrant, SequencePrivilege, TablePrivilege};
use zirbana_postgres::schema::installation::{self, IdentityColumn, Privileges, SchemaChange, SchemaObjects};
use zirbana_postgres::{PostgresError, installation::MAX_IDENTIFIER_LENGTH};

use crate::{errors::JobsError, schedule::PositiveDuration};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_NAME: &str = "jobs";
const DECLARATION: &str = concat!(
    include_str!("schema/objects.sql"),
    include_str!("schema/queues.sql"),
    include_str!("schema/streams.sql"),
    include_str!("schema/jobs.sql"),
    include_str!("schema/workflows.sql"),
    include_str!("schema/outbox.sql"),
    include_str!("schema/moves.sql"),
    include_str!("schema/retention.sql"),
    include_str!("schema/statistics.sql"),
    include_str!("schema/copies.sql"),
);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub struct Schema(Arc<str>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub name: Arc<str>,
    pub declaration: String,
    pub rows: String,
}

impl Definition {
    #[must_use]
    pub fn schema_objects(&self) -> SchemaObjects<'_> {
        let Self { name, declaration, rows } = self;
        let identity_column = Some(IdentityColumn { table: "installation", name: "origin", data_type: "uuid" });
        SchemaObjects { name, declaration, rows, privileges: Privileges::WithheldRoutines, identity_column, .. }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDefinition<Location = QueueLocation> {
    pub name: String,
    pub address: Option<String>,
    pub senders: Vec<String>,
    #[serde(flatten)]
    pub location: Location,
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
    pub former: BTreeSet<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueStorage {
    pub retention: PositiveDuration,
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
    pub name: String,
    pub address: Option<String>,
    pub senders: Vec<String>,
    pub residence: Residence,
    pub former: BTreeMap<Uuid, Uuid>,
    pub is_retired: bool,
    pub contents: BTreeSet<Contents>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Residence {
    Stored { storage: QueueStorage },
    Closing { storage: QueueStorage, id: Uuid, target: Uuid },
    Copied { storage: QueueStorage, id: Uuid, source: Uuid },
    Remote { destination: Option<String>, is_stream: bool, receiver: Option<Uuid> },
    Frozen { destination: Option<String>, is_stream: bool, id: Uuid, target: Uuid },
    Reserved { destination: Option<String>, is_stream: bool, id: Uuid, source: Uuid },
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

impl StoredQueue {
    #[must_use]
    pub const fn storage(&self) -> Option<&QueueStorage> {
        match &self.residence {
            Residence::Stored { storage } | Residence::Closing { storage, .. } | Residence::Copied { storage, .. } => Some(storage),
            Residence::Remote { .. } | Residence::Frozen { .. } | Residence::Reserved { .. } => None,
        }
    }

    #[must_use]
    pub const fn is_stored(&self) -> bool { self.storage().is_some() }

    #[must_use]
    pub const fn is_stream(&self) -> bool {
        match &self.residence {
            Residence::Stored { storage } | Residence::Closing { storage, .. } | Residence::Copied { storage, .. } => storage.stream.is_some(),
            Residence::Remote { is_stream, .. } | Residence::Frozen { is_stream, .. } | Residence::Reserved { is_stream, .. } => *is_stream,
        }
    }

    #[must_use]
    pub fn destination(&self) -> Option<&str> {
        match &self.residence {
            Residence::Stored { .. } | Residence::Closing { .. } | Residence::Copied { .. } => None,
            Residence::Remote { destination, .. } | Residence::Frozen { destination, .. } | Residence::Reserved { destination, .. } => destination.as_deref(),
        }
    }

    #[must_use]
    pub fn definition(&self) -> QueueDefinition {
        let remote = || QueueLocation::Remote { destination: self.destination().map(str::to_owned), receiver: None, is_stream: self.is_stream() };
        let location = self.storage().map_or_else(remote, |storage| QueueLocation::Local(*storage));
        QueueDefinition { name: self.name.clone(), address: self.address.clone(), senders: self.senders.clone(), location }
    }

    #[must_use]
    pub fn holds(&self, contents: Contents) -> bool { self.contents.contains(&contents) }

    #[must_use]
    pub fn is_publishing(&self) -> bool { !self.is_stored() && (!self.is_retired || self.holds(Contents::Undelivered)) }

    #[must_use]
    pub fn needs_worker(&self) -> bool { self.holds(Contents::Work) || !self.is_retired && self.is_stored() }

    #[must_use]
    pub fn is_drained(&self) -> bool { self.is_retired && !self.holds(Contents::Records) && !self.holds(Contents::Expiring) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub origin: Uuid,
    pub runs_schedules: bool,
    pub queues: BTreeMap<String, StoredQueue>,
}

impl Default for Installation {
    fn default() -> Self { Self { origin: Uuid::nil(), runs_schedules: true, queues: BTreeMap::new() } }
}

impl Installation {
    #[must_use]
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
    #[must_use]
    pub fn contents(self) -> Option<T> {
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

impl Default for Schema {
    fn default() -> Self { Self(DEFAULT_NAME.into()) }
}

impl Schema {
    pub const OLDEST_MAJOR: NonZero<u16> = NonZero::new(19).unwrap();
    pub const WORKER: SchemaGrant<'static> = SchemaGrant {
        tables: &[TablePrivilege::Select, TablePrivilege::Insert, TablePrivilege::Update, TablePrivilege::Delete],
        sequences: &[SequencePrivilege::Usage, SequencePrivilege::Select],
        routines: Routines::All,
    };
    pub const PRODUCER: SchemaGrant<'static> = SchemaGrant { tables: &[], sequences: &[], routines: Routines::Named(&["send", "send_batch", "signal"]) };

    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        let is_identifier = (1..=MAX_IDENTIFIER_LENGTH).contains(&name.len()) && !name.starts_with("pg_") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        is_identifier.then(|| Self(name.into()))
    }

    #[must_use]
    pub fn definition(&self) -> Definition {
        let [declaration, rows] = [DECLARATION, "insert into jobs.installation default values on conflict (one) do nothing"].map(|text| self.qualify(text).into_owned());
        Definition { name: Arc::clone(&self.0), declaration, rows }
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, JobsError> { installation::install(connection, &self.definition().schema_objects()).await.map_err(self.failed()) }

    pub async fn reconcile(&self, connection: &mut PgConnection, owner: Option<&str>) -> Result<SchemaChange, JobsError> {
        installation::reconcile(connection, &SchemaObjects { owner, ..self.definition().schema_objects() }).await.map_err(self.failed())
    }

    pub async fn installed(&self, connection: &mut PgConnection, owner: Option<&str>) -> Result<Installed, JobsError> {
        self.read(connection, owner, async |connection| self.installation(connection, None).await).await
    }

    pub(super) async fn installation(&self, connection: &mut PgConnection, queue: Option<&str>) -> Result<Installation, JobsError> {
        let installation = "SELECT origin, schedules_from < 'infinity', jobs.queues($1) FROM jobs.installation";
        let (origin, runs_schedules, Json(queues)) = sqlx::query_as(self.sql(installation)).bind(queue).fetch_one(connection).await?;
        Ok(Installation { origin, runs_schedules, queues })
    }

    pub(super) async fn read<T>(&self, connection: &mut PgConnection, owner: Option<&str>, question: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Result<Installed<T>, JobsError> {
        match installation::is_current(&mut *connection, &self.definition().schema_objects()).await {
            Ok(None) => Ok(Installed::Absent),
            Err(PostgresError::UnmanagedSchema { .. }) => Ok(Installed::Foreign),
            Ok(Some(true)) => question(connection).await.map(Installed::Current),
            Ok(Some(false)) => match undone(connection, &question).await {
                Ok(answer) => Ok(Installed::Behind(answer)),
                Err(_) => {
                    let upgraded = async |connection: &mut PgConnection| {
                        self.reconcile(connection, owner).await?;
                        question(connection).await
                    };
                    undone(connection, upgraded).await.map(Installed::Behind)
                }
            },
            Err(source) => Err(self.failed()(source)),
        }
    }

    pub(super) fn failed(&self) -> impl Fn(PostgresError) -> JobsError {
        |source| match source.code() {
            Some("55P03") => JobsError::SchemaInUse { schema: self.to_string(), source: Arc::new(source) },
            _ => JobsError::Schema { schema: self.to_string(), source: Arc::new(source) },
        }
    }

    pub async fn declare(&self, connection: &mut PgConnection, owner: Option<&str>, queues: &[QueueDefinition]) -> Result<BTreeMap<String, StoredQueue>, JobsError> {
        Box::pin(self.reconcile(&mut *connection, owner)).await?;
        let Json(stored) = sqlx::query_scalar(self.sql("SELECT jobs.declare_queues($1)")).bind(Json(queues)).fetch_one(connection).await?;
        Ok(stored)
    }

    #[must_use]
    pub fn fork_statement(&self, history: History) -> String {
        let statement = self.qualify(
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

    pub async fn identity(&self, executor: impl PgExecutor<'_>) -> Result<Uuid, JobsError> { Ok(sqlx::query_scalar(self.sql("SELECT origin FROM jobs.installation")).fetch_one(executor).await?) }

    pub async fn record_recoverable_since(&self, executor: impl PgExecutor<'_>, since: Option<Timestamp>) -> Result<(), JobsError> {
        Ok(sqlx::query(self.sql("SELECT jobs.record_recoverable_since($1)")).bind(since.map(jiff_sqlx::Timestamp::from)).execute(executor).await.map(drop)?)
    }

    pub async fn hold_deliveries(&self, transaction: &mut Transaction<'_, sqlx::Postgres>) -> Result<(), JobsError> {
        let hold = "do $hold$ begin
            if to_regclass('jobs.inbox_position') is not null then
                lock table jobs.inbox_position in share mode;
            end if;
        end $hold$";
        Ok(sqlx::raw_sql(self.sql(hold)).execute(&mut **transaction).await.map(drop)?)
    }

    pub async fn define(&self, executor: impl PgExecutor<'_>, queue: &QueueDefinition) -> Result<(), JobsError> {
        Ok(sqlx::query(self.sql("SELECT jobs.define_queue($1)")).bind(Json(queue)).execute(executor).await.map(drop)?)
    }

    pub(super) fn sql(&self, text: &'static str) -> SqlStr { AssertSqlSafe(self.qualify(text)).into_sql_str() }

    pub(super) fn relation(&self, name: &str) -> String { format!("\"{self}\".{name}") }

    fn qualify(&self, text: &'static str) -> Cow<'static, str> {
        match &*self.0 {
            DEFAULT_NAME => Cow::Borrowed(text),
            name => {
                let own = format!("\"{name}\".");
                let is_inside_name = |before: &str| before.ends_with(|last: char| last.is_ascii_alphanumeric() || last == '_');
                let renamed = text.split_inclusive("jobs.").map(|part| match part.strip_suffix("jobs.") {
                    Some(before) if !is_inside_name(before) => [before, own.as_str()].concat(),
                    Some(_) | None => part.to_owned(),
                });
                Cow::Owned(renamed.collect())
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn undone<T>(connection: &mut PgConnection, question: impl AsyncFnOnce(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, JobsError> {
    let mut transaction = connection.begin().await?;
    let answer = question(&mut transaction).await;
    let rollback = transaction.rollback().await.map_err(JobsError::from);
    answer.and_then(|answer| rollback.map(|()| answer))
}
