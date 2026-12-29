use core::{num::NonZero, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor, PgPool, Row, SqlSafeStr, SqlStr, Transaction, types::Json};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_postgres::schema::installation::{self, IdentityColumn, SchemaChange, SchemaObjects};
use zirbana_postgres::{PostgresError, installation::MAX_IDENTIFIER_LENGTH, roles::privileges::SchemaGrant};

use super::{REQUEST_LIMIT, with_connection};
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
        SchemaObjects { name, declaration, rows, private_functions: true, identity_column, .. }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDefinition {
    pub name: String,
    pub address: Option<String>,
    pub senders: Vec<String>,
    #[serde(flatten)]
    pub location: QueueLocation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QueueLocation {
    Remote { app: String, database: Option<String>, is_stream: bool },
    Local { retention: PositiveDuration, stream: Option<StreamStorage> },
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
    pub route: Uuid,
    pub is_retired: bool,
    pub contents: BTreeSet<Contents>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Contents {
    Work,
    Expiring,
    Records,
    Undelivered,
}

impl StoredQueue {
    #[must_use]
    pub fn destination(&self) -> Option<&str> {
        match &self.definition.location {
            QueueLocation::Remote { app, database, .. } => Some(database.as_ref().unwrap_or(app)),
            QueueLocation::Local { .. } => None,
        }
    }

    #[must_use]
    pub fn holds(&self, contents: Contents) -> bool { self.contents.contains(&contents) }

    #[must_use]
    pub fn is_publishing(&self) -> bool { self.destination().is_some() && (!self.is_retired || self.holds(Contents::Undelivered)) }

    #[must_use]
    pub fn needs_worker(&self) -> bool { self.holds(Contents::Work) || !self.is_retired && self.destination().is_none() }

    #[must_use]
    pub fn is_drained(&self) -> bool { self.is_retired && !self.holds(Contents::Records) && !self.holds(Contents::Expiring) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    Absent,
    Foreign,
    Behind,
    Current(BTreeMap<String, StoredQueue>),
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
    pub const WORKER: SchemaGrant<'static> = SchemaGrant { tables: &["SELECT", "INSERT", "UPDATE", "DELETE"], sequences: &["USAGE", "SELECT"], routines: None };
    pub const PRODUCER: SchemaGrant<'static> = SchemaGrant { tables: &[], sequences: &[], routines: Some(&["send", "send_batch", "signal"]) };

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

    pub async fn installed(&self, connection: &mut PgConnection) -> Result<Installed, JobsError> {
        match installation::is_current(&mut *connection, &self.definition().schema_objects()).await {
            Ok(None) => Ok(Installed::Absent),
            Err(PostgresError::UnmanagedSchema { .. }) => Ok(Installed::Foreign),
            Ok(Some(false)) => Ok(Installed::Behind),
            Ok(Some(true)) => self.queues(connection).await.map(Installed::Current),
            Err(source) => Err(self.failed()(source)),
        }
    }

    pub async fn upgraded_queues(&self, connection: &mut PgConnection, owner: &str) -> Result<BTreeMap<String, StoredQueue>, JobsError> {
        let mut transaction = connection.begin().await?;
        let observed = async {
            self.reconcile(&mut transaction, Some(owner)).await?;
            self.queues(&mut *transaction).await
        }
        .await;
        let rollback = transaction.rollback().await.map_err(JobsError::from);
        observed.and_then(|queues| rollback.map(|()| queues))
    }

    fn failed(&self) -> impl Fn(PostgresError) -> JobsError {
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

    fn qualify(&self, text: &'static str) -> Cow<'static, str> {
        match &*self.0 {
            DEFAULT_NAME => Cow::Borrowed(text),
            name => Cow::Owned(text.replace("jobs.", &format!("\"{name}\"."))),
        }
    }

    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> {
        let wait = sqlx::query_scalar::<_, jiff_sqlx::Span>(self.sql("SELECT jobs.maintain()")).fetch_one(executor).await?;
        Ok(Duration::try_from(wait.to_jiff()).unwrap_or(REQUEST_LIMIT))
    }

    pub(super) async fn keep_maintained(&self, pool: &PgPool) -> ! {
        loop {
            let next = with_connection(pool, REQUEST_LIMIT, async |connection| self.maintain(connection).await).await;
            sleep(next.unwrap_or(REQUEST_LIMIT)).await;
        }
    }
}
