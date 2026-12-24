use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{Acquire, AssertSqlSafe, PgConnection, PgExecutor, Postgres, SqlSafeStr, SqlStr};
use zirbana_postgres::schema::comparison::{self, SchemaChange, SchemaObjects};

use crate::duration::PositiveDuration;
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_NAME: &str = "jobs";
const ROWS: &str = "insert into jobs.installation default values on conflict (one) do nothing";
const ROUTINES: &str = concat!(
    include_str!("schema/lookup.sql"),
    include_str!("schema/jobs.sql"),
    include_str!("schema/workflows.sql"),
    include_str!("schema/outbox.sql"),
    include_str!("schema/streams.sql"),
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
        SchemaObjects { name, objects, indexes, routines, rows, private_functions: true, identity_column: Some(("installation", "origin", "uuid")), reconcile_checks_on: &["queue"], .. }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueDefinition {
    pub name: String,
    pub stream: Option<StreamStorage>,
    pub location: QueueLocation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamStorage {
    pub partition_size: NonZero<u32> = const { NonZero::new(200_000).unwrap() },
    pub max_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayWork {
    pub local: bool,
    pub queues: BTreeMap<String, QueueWork>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueWork {
    pub destination: Option<RemoteQueue>,
    pub retired: bool,
    pub retained: bool,
    pub publishing: bool,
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
        let is_identifier = (1..=63).contains(&name.len()) && !name.starts_with("pg_") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        is_identifier.then(|| Self(name.into()))
    }

    #[must_use]
    pub fn definition(&self) -> Definition {
        let [objects, indexes, routines, rows] = [include_str!("schema/objects.sql"), include_str!("schema/indexes.sql"), ROUTINES, ROWS].map(|text| self.qualify(text));
        Definition { name: Arc::clone(&self.0), objects, indexes, routines, rows }
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, JobsError> {
        comparison::install(connection, &self.definition().schema_objects()).await.map_err(|source| JobsError::Schema { schema: self.to_string(), source: Arc::new(source) })
    }

    pub async fn reconcile(&self, connection: &mut PgConnection) -> Result<SchemaChange, JobsError> {
        comparison::reconcile(connection, &self.definition().schema_objects()).await.map_err(|source| JobsError::Schema { schema: self.to_string(), source: Arc::new(source) })
    }

    pub async fn is_installed(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM pg_catalog.pg_namespace n JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
                JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
                WHERE n.nspname = $1 AND c.relname = 'installation' AND c.relkind = 'r' AND a.attname = 'origin' AND a.atttypid = 'uuid'::regtype
            )",
        )
        .bind(&*self.0)
        .fetch_one(executor)
        .await?)
    }

    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<Vec<QueueDefinition>, JobsError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            name: String,
            remote_app: Option<String>,
            remote_database: Option<Json<RemoteDatabase>>,
            retention: i64,
            senders: Vec<String>,
            stream: bool,
            partition_size: Option<i64>,
            max_bytes: Option<i64>,
        }
        let rows = sqlx::query_as::<_, Row>(self.sql(
            "SELECT q.name, q.remote_app, q.remote_database, (extract(epoch FROM q.retention) * 1000000)::bigint AS retention, q.senders, q.stream, s.partition_size, s.max_bytes
             FROM jobs.queue q LEFT JOIN jobs.stream s ON s.name = q.name AND q.stream AND q.remote_app IS NULL WHERE NOT q.retired ORDER BY q.name",
        ));
        let queue = |Row { name, remote_app, remote_database, retention, senders, stream, partition_size, max_bytes }| {
            let storage = stream.then(|| StreamStorage {
                partition_size: partition_size.and_then(|size| NonZero::new(u32::try_from(size).ok()?)).unwrap_or(StreamStorage::default().partition_size),
                max_bytes: max_bytes.and_then(|bytes| NonZero::new(u64::try_from(bytes).ok()?)),
            });
            let retention = u64::try_from(retention).ok().map(Duration::from_micros).and_then(PositiveDuration::new);
            let location = match (remote_app, retention) {
                (Some(app), _) => QueueLocation::Remote { destination: RemoteQueue { app, database: remote_database.map(|Json(database)| database) }, senders },
                (None, Some(retention)) => QueueLocation::Local { retention, senders },
                (None, None) => return Err(sqlx::Error::Decode(format!("queue {name} has no positive retention").into()).into()),
            };
            Ok(QueueDefinition { name, stream: storage, location })
        };
        rows.fetch_all(executor).await?.into_iter().map(queue).collect()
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

    pub async fn retire(&self, executor: impl PgExecutor<'_>, name: &str) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.retire_queue($1)")).bind(name).fetch_one(executor).await?)
    }

    pub async fn has_worker_work(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql(
            "SELECT EXISTS (
                SELECT FROM jobs.queue q WHERE q.remote_app IS NULL AND EXISTS (
                    SELECT FROM jobs.job j WHERE j.queue = q.name AND j.state = 'waiting'
                    UNION ALL SELECT FROM jobs.job j WHERE j.queue = q.name AND j.state = 'dead' AND j.finished_at > statement_timestamp() - q.retention
                    UNION ALL SELECT FROM jobs.stream_buffer b WHERE b.stream = q.name
                    UNION ALL SELECT FROM jobs.stream_record r WHERE r.stream = q.name
                )
            )",
        ))
        .fetch_one(executor)
        .await?)
    }

    pub async fn relay_work<'connection>(&self, source: impl Acquire<'connection, Database = Postgres>) -> Result<RelayWork, JobsError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            name: String,
            remote_app: Option<String>,
            remote_database: Option<Json<RemoteDatabase>>,
            retired: bool,
            retained: bool,
            publishing: bool,
        }
        let mut connection = source.acquire().await?;
        let rows = sqlx::query_as::<_, Row>(self.sql(
            "SELECT q.name, q.remote_app, q.remote_database, q.retired, jobs.holds_records(q) AS retained,
                    q.remote_app IS NOT NULL AND (NOT q.retired OR EXISTS (SELECT FROM jobs.outbox o WHERE o.queue = q.name AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL)) AS publishing
             FROM jobs.queue q",
        ));
        let queues = rows.fetch_all(&mut *connection).await?.into_iter().map(|Row { name, remote_app, remote_database, retired, retained, publishing }| {
            let destination = remote_app.map(|app| RemoteQueue { app, database: remote_database.map(|Json(database)| database) });
            (name, QueueWork { destination, retired, retained, publishing })
        });
        let local = sqlx::query_scalar(self.sql(
            "SELECT EXISTS (SELECT FROM jobs.job UNION ALL SELECT FROM jobs.signal UNION ALL SELECT FROM jobs.attempt_result UNION ALL SELECT FROM jobs.stream_buffer UNION ALL SELECT FROM jobs.stream_record)",
        ));
        Ok(RelayWork { local: local.fetch_one(&mut *connection).await?, queues: queues.collect() })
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
