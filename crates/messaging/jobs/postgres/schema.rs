use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor, SqlSafeStr, SqlStr};

use crate::duration::PositiveDuration;
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_NAME: &str = "jobs";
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
    pub types: String,
    pub tables: String,
    pub indexes: String,
    pub routines: String,
    pub rows: String,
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
    Remote { app: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayWork {
    pub local: bool,
    pub outbound: BTreeMap<String, String>,
    pub receivers: BTreeSet<String>,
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
        let [types, tables, indexes, routines, rows] =
            [include_str!("schema/types.sql"), include_str!("schema/tables.sql"), include_str!("schema/indexes.sql"), ROUTINES, include_str!("schema/rows.sql")].map(|text| self.qualify(text));
        let routines = format!("{routines}\nrevoke execute on all functions in schema \"{self}\" from public;\n");
        Definition { name: Arc::clone(&self.0), types, tables, indexes, routines, rows }
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, JobsError> {
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql("SET LOCAL search_path = pg_catalog, pg_temp").execute(&mut *transaction).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(self.qualify("jobs.schema")).execute(&mut *transaction).await?;
        let absent = !self.is_installed(&mut *transaction).await?;
        if absent {
            let Definition { name, types, tables, indexes, routines, rows } = self.definition();
            for statements in [format!("CREATE SCHEMA \"{name}\""), types, tables, indexes, routines, rows] {
                sqlx::raw_sql(AssertSqlSafe(statements)).execute(&mut *transaction).await?;
            }
        }
        transaction.commit().await?;
        Ok(absent)
    }

    pub async fn is_installed(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar("SELECT to_regnamespace(quote_ident($1)) IS NOT NULL").bind(&*self.0).fetch_one(executor).await?)
    }

    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<Vec<QueueDefinition>, JobsError> {
        let rows = sqlx::query_as::<_, (String, Option<String>, i64, Vec<String>, bool, Option<i64>, Option<i64>)>(self.sql(
            "SELECT q.name, q.remote_app, (extract(epoch FROM q.retention) * 1000000)::bigint, q.senders, q.stream, s.partition_size, s.max_bytes
             FROM jobs.queue q LEFT JOIN jobs.stream s ON s.name = q.name AND q.stream AND q.remote_app IS NULL WHERE NOT q.retired ORDER BY q.name",
        ));
        let queue = |(name, remote_app, retention, senders, is_stream, partition_size, max_bytes): (String, Option<String>, i64, Vec<String>, bool, Option<i64>, Option<i64>)| {
            let storage = is_stream.then(|| StreamStorage {
                partition_size: partition_size.and_then(|size| NonZero::new(u32::try_from(size).ok()?)).unwrap_or(StreamStorage::default().partition_size),
                max_bytes: max_bytes.and_then(|bytes| NonZero::new(u64::try_from(bytes).ok()?)),
            });
            let retention = u64::try_from(retention).ok().map(Duration::from_micros).and_then(PositiveDuration::new);
            let location = match (remote_app, retention) {
                (Some(app), _) => QueueLocation::Remote { app },
                (None, Some(retention)) => QueueLocation::Local { retention, senders },
                (None, None) => return Err(sqlx::Error::Decode(format!("queue {name} has no positive retention").into()).into()),
            };
            Ok(QueueDefinition { name, stream: storage, location })
        };
        rows.fetch_all(executor).await?.into_iter().map(queue).collect()
    }

    pub async fn define(&self, executor: impl PgExecutor<'_>, queue: &QueueDefinition) -> Result<(), JobsError> {
        let QueueDefinition { name, stream, location } = queue;
        let (retention, senders, app) = match location {
            QueueLocation::Local { retention, senders } => (Some(retention.get()), senders.as_slice(), None),
            QueueLocation::Remote { app } => (None, [].as_slice(), Some(app)),
        };
        let storage = stream.unwrap_or_default();
        let define = sqlx::query(self.sql("SELECT jobs.define_queue($1, $2, $3, $4, $5, $6, $7)")).bind(name).bind(stream.is_some()).bind(retention).bind(senders).bind(app);
        let max_bytes = storage.max_bytes.map(|bytes| i64::try_from(bytes.get()).unwrap_or(i64::MAX));
        define.bind(NonZero::<i64>::from(storage.partition_size)).bind(max_bytes).execute(executor).await?;
        Ok(())
    }

    pub async fn retire(&self, executor: impl PgExecutor<'_>, name: &str) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.retire_queue($1)")).bind(name).fetch_one(executor).await?)
    }

    pub async fn relay_work(&self, executor: impl PgExecutor<'_>) -> Result<RelayWork, JobsError> {
        let work = sqlx::query_as::<_, (bool, Json<BTreeMap<String, String>>, Vec<String>)>(self.sql(
            "SELECT EXISTS (SELECT 1 FROM jobs.job UNION ALL SELECT 1 FROM jobs.signal UNION ALL SELECT 1 FROM jobs.attempt_result
                            UNION ALL SELECT 1 FROM jobs.stream_buffer UNION ALL SELECT 1 FROM jobs.stream_record
                            UNION ALL SELECT 1 FROM jobs.stream_partition p JOIN jobs.stream s ON s.name = p.stream WHERE p.end_position <= s.next_position),
                    coalesce((SELECT jsonb_object_agg(q.name, q.remote_app) FROM jobs.queue q WHERE q.remote_app IS NOT NULL
                              AND (q.pruned_through > q.receipts_pruned_through OR EXISTS (SELECT FROM jobs.outbox o WHERE o.queue = q.name))), '{}'),
                    ARRAY(SELECT q.name FROM jobs.queue q WHERE q.remote_app IS NULL)",
        ));
        let (local, Json(outbound), receivers) = work.fetch_one(executor).await?;
        Ok(RelayWork { local, outbound, receivers: receivers.into_iter().collect() })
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
