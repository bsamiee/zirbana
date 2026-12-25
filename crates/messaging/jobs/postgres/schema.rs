use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor, SqlSafeStr, SqlStr};
use zirbana_postgres::PostgresError;
use zirbana_postgres::installation::MAX_IDENTIFIER_LENGTH;
use zirbana_postgres::roles::privileges::SchemaGrant;
use zirbana_postgres::schema::installation::{self, IdentityColumn, SchemaChange, SchemaObjects};

use crate::duration::PositiveDuration;
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_NAME: &str = "jobs";
const DECLARATION: &str = concat!(
    include_str!("schema/objects.sql"),
    include_str!("schema/lookup.sql"),
    include_str!("schema/streams.sql"),
    include_str!("schema/jobs.sql"),
    include_str!("schema/workflows.sql"),
    include_str!("schema/outbox.sql"),
    include_str!("schema/retention.sql"),
);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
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
        SchemaObjects { name, declaration, rows, private_functions: true, identity_column, .. }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct QueueDefinition {
    pub name: String,
    pub senders: Vec<String>,
    pub location: QueueLocation,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueLocation {
    Local { retention: PositiveDuration, stream: Option<StreamStorage> },
    Remote { destination: RemoteQueue, is_stream: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct StreamStorage {
    pub partition_size: NonZero<u32> = const { NonZero::new(200_000).unwrap() },
    pub max_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RemoteQueue {
    pub app: String,
    pub database: Option<RemoteDatabase>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{instance}/{name}")]
pub struct RemoteDatabase {
    pub instance: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Destination {
    App(String),
    Database(RemoteDatabase),
}

impl From<RemoteQueue> for Destination {
    fn from(RemoteQueue { app, database }: RemoteQueue) -> Self { database.map_or(Self::App(app), Self::Database) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RelayWork {
    pub local: bool,
    pub queues: BTreeMap<String, QueueWork>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct QueueWork {
    pub destination: Option<RemoteQueue>,
    pub retired: bool,
    pub retained: bool,
    pub undelivered: bool,
}

impl QueueWork {
    #[must_use]
    pub const fn is_publishing(&self) -> bool { self.destination.is_some() && (!self.retired || self.undelivered) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    Absent,
    Foreign,
    Behind,
    Current(RelayWork),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Default for Schema {
    fn default() -> Self { Self(DEFAULT_NAME.into()) }
}

impl fmt::Display for Schema {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl Schema {
    pub const WORKER: SchemaGrant<'static> = SchemaGrant { tables: &["SELECT", "INSERT", "UPDATE", "DELETE"], sequences: &["USAGE", "SELECT"], routines: None };
    pub const PRODUCER: SchemaGrant<'static> = SchemaGrant { tables: &[], sequences: &[], routines: Some(&["send", "send_batch", "signal"]) };

    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        let is_identifier = (1..=MAX_IDENTIFIER_LENGTH).contains(&name.len()) && !name.starts_with("pg_") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        is_identifier.then(|| Self(name.into()))
    }

    #[must_use]
    pub fn definition(&self) -> Definition {
        let [declaration, rows] = [DECLARATION, "insert into jobs.installation default values on conflict (one) do nothing"].map(|text| self.qualify(text));
        Definition { name: Arc::clone(&self.0), declaration, rows }
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, JobsError> { installation::install(connection, &self.definition().schema_objects()).await.map_err(self.failed()) }

    pub async fn reconcile(&self, connection: &mut PgConnection) -> Result<SchemaChange, JobsError> {
        installation::reconcile(connection, &self.definition().schema_objects()).await.map_err(self.failed())
    }

    pub async fn reconcile_owned(&self, connection: &mut PgConnection, owner: &str) -> Result<SchemaChange, JobsError> {
        installation::reconcile(connection, &SchemaObjects { owner: Some(owner), ..self.definition().schema_objects() }).await.map_err(self.failed())
    }

    pub async fn installed(&self, connection: &mut PgConnection) -> Result<Installed, JobsError> {
        match installation::is_current(&mut *connection, &self.definition().schema_objects()).await {
            Ok(None) => Ok(Installed::Absent),
            Err(PostgresError::UnmanagedSchema { .. }) => Ok(Installed::Foreign),
            Ok(Some(false)) => Ok(Installed::Behind),
            Ok(Some(true)) => self.relay_work(connection).await.map(Installed::Current),
            Err(source) => Err(self.failed()(source)),
        }
    }

    pub async fn upgraded_work(&self, connection: &mut PgConnection, owner: &str) -> Result<RelayWork, JobsError> {
        let mut transaction = connection.begin().await?;
        self.reconcile_owned(&mut transaction, owner).await?;
        let work = self.relay_work(&mut *transaction).await?;
        transaction.rollback().await?;
        Ok(work)
    }

    fn failed(&self) -> impl Fn(PostgresError) -> JobsError { |source| JobsError::Schema { schema: self.to_string(), source: Arc::new(source) } }

    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<Vec<QueueDefinition>, JobsError> {
        let Json(queues) = sqlx::query_scalar(self.sql(
            "SELECT coalesce(json_agg(json_build_object('name', q.name, 'senders', q.senders, 'location', CASE WHEN q.remote_app IS NULL
                 THEN json_build_object('local', json_build_object('retention', (extract(epoch FROM q.retention) * 1000000)::bigint || 'us',
                                                                   'stream', CASE WHEN q.stream THEN json_build_object('partition_size', s.partition_size, 'max_bytes', s.max_bytes) END))
                 ELSE json_build_object('remote', json_build_object('destination', json_build_object('app', q.remote_app, 'database', q.remote_database), 'is_stream', q.stream))
             END) ORDER BY q.name), '[]')
             FROM jobs.queue q LEFT JOIN jobs.stream s ON s.name = q.name WHERE NOT q.retired",
        ))
        .fetch_one(executor)
        .await?;
        Ok(queues)
    }

    pub async fn define(&self, executor: impl PgExecutor<'_>, queue: &QueueDefinition) -> Result<(), JobsError> {
        let QueueDefinition { name, senders, location } = queue;
        let (is_stream, retention, storage, destination) = match location {
            QueueLocation::Local { retention, stream } => (stream.is_some(), Some(retention.get()), *stream, None),
            QueueLocation::Remote { destination, is_stream } => (*is_stream, None, None, Some(destination)),
        };
        let define = sqlx::query(self.sql("SELECT jobs.define_queue($1, $2, $3, $4, $5, $6, $7, $8)")).bind(name).bind(is_stream).bind(retention).bind(senders);
        let define = define.bind(destination.map(|remote| &remote.app)).bind(storage.map(|storage| NonZero::<i64>::from(storage.partition_size)));
        let define = define.bind(storage.and_then(|storage| storage.max_bytes).map(|bytes| i64::try_from(bytes.get()).unwrap_or(i64::MAX)));
        define.bind(destination.and_then(|remote| remote.database.as_ref()).map(Json)).execute(executor).await?;
        Ok(())
    }

    pub async fn has_worker_work(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql(
            "SELECT EXISTS (
                SELECT FROM jobs.queue q WHERE q.remote_app IS NULL AND EXISTS (
                    SELECT FROM jobs.job j WHERE j.queue = q.name AND j.finished_at IS NULL
                    UNION ALL SELECT FROM jobs.job j WHERE j.queue = q.name AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention
                    UNION ALL SELECT FROM jobs.stream_buffer b WHERE b.stream = q.name
                    UNION ALL SELECT FROM jobs.stream_partition p JOIN jobs.stream s ON s.name = p.stream WHERE p.stream = q.name AND p.first_position < s.next_position
                )
            )",
        ))
        .fetch_one(executor)
        .await?)
    }

    pub async fn relay_work(&self, executor: impl PgExecutor<'_>) -> Result<RelayWork, JobsError> {
        let Json(work) = sqlx::query_scalar(self.sql(
            "SELECT json_build_object(
                 'local', EXISTS (SELECT FROM jobs.job UNION ALL SELECT FROM jobs.signal UNION ALL SELECT FROM jobs.stream_buffer
                                  UNION ALL SELECT FROM jobs.stream_partition p JOIN jobs.stream s ON s.name = p.stream WHERE p.first_position < s.next_position),
                 'queues', coalesce(json_object_agg(q.name, json_build_object(
                     'destination', CASE WHEN q.remote_app IS NOT NULL THEN json_build_object('app', q.remote_app, 'database', q.remote_database) END,
                     'retired', q.retired, 'retained', jobs.holds_records(q),
                     'undelivered', EXISTS (SELECT FROM jobs.outbox o WHERE o.queue = q.name AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL))), '{}'))
             FROM jobs.queue q",
        ))
        .fetch_one(executor)
        .await?;
        Ok(work)
    }

    pub(crate) fn sql(&self, text: &'static str) -> SqlStr {
        match &*self.0 {
            DEFAULT_NAME => text.into_sql_str(),
            _ => AssertSqlSafe(self.qualify(text)).into_sql_str(),
        }
    }

    pub(crate) fn qualify(&self, text: &str) -> String {
        match &*self.0 {
            DEFAULT_NAME => text.to_owned(),
            name => text.replace("jobs.", &format!("\"{name}\".")),
        }
    }
}
