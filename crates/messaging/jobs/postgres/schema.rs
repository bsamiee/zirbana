use core::fmt;
use core::num::NonZero;
use std::sync::Arc;

use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection, PgExecutor, SqlSafeStr, SqlStr};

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
pub enum Role {
    Relay,
    Worker,
    Producer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Privileges {
    pub tables: &'static [&'static str],
    pub sequences: &'static [&'static str],
    pub routines: Routines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routines {
    All,
    Named(&'static [&'static str]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueDefinition {
    pub name: String,
    pub stream: Option<StreamStorage>,
    pub location: QueueLocation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamStorage {
    pub partition_size: NonZero<u32>,
    pub max_bytes: Option<NonZero<u64>>,
}

impl Default for StreamStorage {
    fn default() -> Self { Self { partition_size: const { NonZero::new(200_000).unwrap() }, max_bytes: None } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueLocation {
    Local { retention: PositiveDuration, senders: Vec<String> },
    Remote { app: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Role {
    #[must_use]
    pub const fn privileges(self) -> Option<Privileges> {
        match self {
            Self::Relay => None,
            Self::Worker => Some(Privileges { tables: &["SELECT", "INSERT", "UPDATE", "DELETE"], sequences: &["USAGE", "SELECT"], routines: Routines::All }),
            Self::Producer => Some(Privileges { tables: &[], sequences: &[], routines: Routines::Named(&["send", "signal"]) }),
        }
    }
}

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
        let absent = sqlx::query_scalar::<_, bool>("SELECT to_regnamespace(quote_ident($1)) IS NULL").bind(&*self.0).fetch_one(&mut *transaction).await?;
        if absent {
            let Definition { name, types, tables, indexes, routines, rows } = self.definition();
            for statements in [format!("CREATE SCHEMA \"{name}\""), types, tables, indexes, routines, rows] {
                sqlx::raw_sql(AssertSqlSafe(statements)).execute(&mut *transaction).await?;
            }
        }
        transaction.commit().await?;
        Ok(absent)
    }

    pub async fn queues<'executor>(&self, executor: impl PgExecutor<'executor>) -> Result<Vec<QueueDefinition>, JobsError> {
        #[derive(FromRow)]
        struct Row {
            name: String,
            stream: bool,
            remote_app: Option<String>,
            retention: i64,
            senders: Vec<String>,
            partition_size: Option<i64>,
            max_bytes: Option<i64>,
        }
        let rows = sqlx::query_as::<_, Row>(self.sql(
            "SELECT q.name, q.stream, q.remote_app, (extract(epoch FROM q.retention) * 1000000)::bigint AS retention, q.senders, s.partition_size, s.max_bytes
             FROM jobs.queue q LEFT JOIN jobs.stream s ON s.name = q.name AND q.stream AND q.remote_app IS NULL ORDER BY q.name",
        ));
        rows.fetch_all(executor)
            .await?
            .into_iter()
            .map(|Row { name, stream, remote_app, retention, senders, partition_size, max_bytes }| {
                let default = StreamStorage::default();
                let storage = StreamStorage {
                    partition_size: partition_size.and_then(|size| NonZero::new(u32::try_from(size).ok()?)).unwrap_or(default.partition_size),
                    max_bytes: max_bytes.and_then(|bytes| NonZero::new(u64::try_from(bytes).ok()?)),
                };
                let location = match remote_app {
                    Some(app) => QueueLocation::Remote { app },
                    None => QueueLocation::Local {
                        retention: u64::try_from(retention)
                            .ok()
                            .and_then(|micros| PositiveDuration::new(core::time::Duration::from_micros(micros)))
                            .ok_or_else(|| sqlx::Error::Decode(format!("queue {name} has no positive retention").into()))?,
                        senders,
                    },
                };
                Ok(QueueDefinition { name, stream: stream.then_some(storage), location })
            })
            .collect()
    }

    pub async fn define<'executor>(&self, executor: impl PgExecutor<'executor>, queue: &QueueDefinition) -> Result<(), JobsError> {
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
