use core::fmt;
use std::sync::Arc;

use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection, PgExecutor, SqlSafeStr, SqlStr};

use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::queue::QueueKind;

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
    pub kind: QueueKind,
    pub location: QueueLocation,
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
        }
        let rows = sqlx::query_as::<_, Row>(self.sql("SELECT name, stream, remote_app, (extract(epoch FROM retention) * 1000000)::bigint AS retention, senders FROM jobs.queue ORDER BY name"));
        rows.fetch_all(executor)
            .await?
            .into_iter()
            .map(|Row { name, stream, remote_app, retention, senders }| {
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
                Ok(QueueDefinition { name, kind: if stream { QueueKind::Stream } else { QueueKind::Queue }, location })
            })
            .collect()
    }

    pub async fn define<'executor>(&self, executor: impl PgExecutor<'executor>, queue: &QueueDefinition) -> Result<(), JobsError> {
        let QueueDefinition { name, kind, location } = queue;
        let (retention, senders, app) = match location {
            QueueLocation::Local { retention, senders } => (Some(retention.get()), senders.as_slice(), None),
            QueueLocation::Remote { app } => (None, [].as_slice(), Some(app)),
        };
        let define = sqlx::query(self.sql("SELECT jobs.define_queue($1, $2, $3, $4, $5)")).bind(name).bind(*kind == QueueKind::Stream).bind(retention).bind(senders).bind(app);
        define.execute(executor).await?;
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
