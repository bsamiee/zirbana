use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor, SqlSafeStr, SqlStr};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::installation::{self, SchemaChange, SchemaObjects};
use zirbana_postgres::server::MAX_IDENTIFIER_LENGTH;

use crate::duration::PositiveDuration;
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_NAME: &str = "jobs";
const ROWS: &str = "insert into jobs.installation default values on conflict (one) do nothing";
const ROUTINES: &str = concat!(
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
    pub objects: String,
    pub indexes: String,
    pub routines: String,
    pub rows: String,
}

impl Definition {
    #[must_use]
    pub fn schema_objects(&self) -> SchemaObjects<'_> {
        let Self { name, objects, indexes, routines, rows } = self;
        SchemaObjects { name, objects, indexes, routines, rows, private_functions: true, identity_column: Some(("installation", "origin", "uuid")), .. }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Privileges {
    pub tables: &'static [&'static str],
    pub sequences: &'static [&'static str],
    pub routines: Option<&'static [&'static str]>,
}

impl Privileges {
    pub const WORKER: Self = Self { tables: &["SELECT", "INSERT", "UPDATE", "DELETE"], sequences: &["USAGE", "SELECT"], routines: None };
    pub const PRODUCER: Self = Self { tables: &[], sequences: &[], routines: Some(&["send", "signal"]) };
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct QueueDefinition {
    pub name: String,
    pub stream: Option<StreamStorage>,
    pub location: QueueLocation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct StreamStorage {
    pub partition_size: NonZero<u32> = const { NonZero::new(200_000).unwrap() },
    pub max_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueLocation {
    Local { retention: PositiveDuration, senders: Vec<String> },
    Remote { destination: RemoteQueue, senders: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RemoteQueue {
    pub app: String,
    pub database: Option<RemoteDatabase>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDatabase {
    pub instance: String,
    pub name: String,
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
    pub publishing: bool,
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
    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        let is_identifier = (1..=MAX_IDENTIFIER_LENGTH).contains(&name.len()) && !name.starts_with("pg_") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        is_identifier.then(|| Self(name.into()))
    }

    #[must_use]
    pub fn definition(&self) -> Definition {
        let [objects, indexes, routines, rows] = [include_str!("schema/objects.sql"), include_str!("schema/indexes.sql"), ROUTINES, ROWS].map(|text| self.qualify(text));
        Definition { name: Arc::clone(&self.0), objects, indexes, routines, rows }
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, JobsError> { installation::install(connection, &self.definition().schema_objects()).await.map_err(self.failed()) }

    pub async fn reconcile(&self, connection: &mut PgConnection) -> Result<SchemaChange, JobsError> {
        installation::reconcile(connection, &self.definition().schema_objects()).await.map_err(self.failed())
    }

    pub async fn reconcile_owned(&self, connection: &mut PgConnection, owner: &str) -> Result<SchemaChange, JobsError> {
        installation::reconcile_owned(connection, owner, &self.definition().schema_objects()).await.map_err(self.failed())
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
            "SELECT coalesce(json_agg(json_build_object(
                 'name', q.name, 'stream', CASE WHEN q.stream THEN json_build_object('partition_size', coalesce(s.partition_size, 200000), 'max_bytes', s.max_bytes) END,
                 'location', CASE WHEN q.remote_app IS NULL
                      THEN json_build_object('local', json_build_object('retention', (extract(epoch FROM q.retention) * 1000000)::bigint || 'us', 'senders', q.senders))
                                  ELSE json_build_object('remote', json_build_object('destination', json_build_object('app', q.remote_app, 'database', q.remote_database), 'senders', q.senders)) END
             ) ORDER BY q.name), '[]')
             FROM jobs.queue q LEFT JOIN jobs.stream s ON s.name = q.name AND q.remote_app IS NULL WHERE NOT q.retired",
        ))
        .fetch_one(executor)
        .await?;
        Ok(queues)
    }

    pub async fn define(&self, executor: impl PgExecutor<'_>, queue: &QueueDefinition) -> Result<(), JobsError> {
        let QueueDefinition { name, stream, location } = queue;
        let (retention, senders, app, database) = match location {
            QueueLocation::Local { retention, senders } => (Some(retention.get()), senders.as_slice(), None, None),
            QueueLocation::Remote { destination, senders } => (None, senders.as_slice(), Some(&destination.app), destination.database.as_ref().map(Json)),
        };
        let storage = stream.unwrap_or_default();
        let define = sqlx::query(self.sql("SELECT jobs.define_queue($1, $2, $3, $4, $5, $6, $7, $8)")).bind(name).bind(stream.is_some()).bind(retention).bind(senders).bind(app);
        let max_bytes = storage.max_bytes.map(|bytes| i64::try_from(bytes.get()).unwrap_or(i64::MAX));
        define.bind(NonZero::<i64>::from(storage.partition_size)).bind(max_bytes).bind(database).execute(executor).await?;
        Ok(())
    }

    pub async fn has_worker_work(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql(
            "SELECT EXISTS (
                SELECT FROM jobs.queue q WHERE q.remote_app IS NULL AND EXISTS (
                    SELECT FROM jobs.job j WHERE j.queue = q.name AND j.finished_at IS NULL
                    UNION ALL SELECT FROM jobs.job j WHERE j.queue = q.name AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention
                    UNION ALL SELECT FROM jobs.stream_buffer b WHERE b.stream = q.name
                    UNION ALL SELECT FROM jobs.stream_record r WHERE r.stream = q.name
                )
            )",
        ))
        .fetch_one(executor)
        .await?)
    }

    pub async fn relay_work(&self, executor: impl PgExecutor<'_>) -> Result<RelayWork, JobsError> {
        let Json(work) = sqlx::query_scalar(self.sql(
            "SELECT json_build_object(
                 'local', EXISTS (SELECT FROM jobs.job UNION ALL SELECT FROM jobs.signal UNION ALL SELECT FROM jobs.stream_buffer UNION ALL SELECT FROM jobs.stream_record),
                 'queues', coalesce(json_object_agg(q.name, json_build_object(
                     'destination', CASE WHEN q.remote_app IS NOT NULL THEN json_build_object('app', q.remote_app, 'database', q.remote_database) END,
                     'retired', q.retired, 'retained', jobs.holds_records(q),
                     'publishing', q.remote_app IS NOT NULL AND (NOT q.retired OR EXISTS (
                         SELECT FROM jobs.outbox o WHERE o.queue = q.name AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL)))), '{}'))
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
