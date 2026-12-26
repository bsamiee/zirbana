use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sqlx::{AssertSqlSafe, Connection, Executor};
use sqlx_sqlite::{Sqlite, SqliteAutoVacuum, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::sync::OnceCell;

use super::StoreError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
    persistent_schema: &'static str,
    derived_schema: &'static str,
    reader: Arc<OnceCell<SqlitePool>>,
    writer: Arc<OnceCell<SqlitePool>>,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct SchemaObject {
    kind: String,
    name: String,
    owner: String,
    sql: String,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Queued<Item: DeserializeOwned> {
    pub sequence: i64,
    pub destination: String,
    #[sqlx(json)]
    pub item: Item,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type)]
#[serde(transparent)]
#[sqlx(transparent)]
pub struct UnixNanos(i64);

impl From<Timestamp> for UnixNanos {
    fn from(at: Timestamp) -> Self {
        let nanos = at.as_nanosecond();
        Self(i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX }))
    }
}

impl From<UnixNanos> for Timestamp {
    fn from(UnixNanos(nanos): UnixNanos) -> Self { Self::from_nanosecond(nanos.into()).unwrap_or(Self::UNIX_EPOCH) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Database {
    #[must_use]
    pub fn new(path: &Path, persistent_schema: &'static str) -> Self {
        Self { path: std::path::absolute(path).unwrap_or_else(|_| path.to_owned()), persistent_schema, derived_schema: "", reader: Arc::default(), writer: Arc::default() }
    }

    #[must_use]
    pub fn with_derived_schema(self, derived_schema: &'static str) -> Self { Self { derived_schema, ..self } }

    pub async fn reader(&self) -> Result<SqlitePool, StoreError> {
        let reader = match self.reader.get() {
            None if !fs_err::tokio::try_exists(&self.path).await.map_err(|source| self.unopened(source.into()))? => self.schema_template().await.map(|(empty, ..)| empty),
            _ => self.reader.get_or_try_init(|| self.open_reader()).await.cloned(),
        };
        reader.map_err(|error| self.unopened(error))
    }

    pub async fn writer(&self) -> Result<&SqlitePool, StoreError> { self.writer.get_or_try_init(|| self.create()).await.map_err(|error| self.unopened(error)) }

    fn unopened(&self, error: sqlx::Error) -> StoreError { StoreError::Open { path: self.path.clone(), error } }

    async fn open_reader(&self) -> sqlx::Result<SqlitePool> {
        let pool = SqlitePoolOptions::new().connect_with(SqliteConnectOptions::new().filename(&self.path).read_only(true)).await?;
        let ((_, persistent, derived), stored) = (self.schema_template().await?, schema_objects(&pool).await?);
        if !persistent.iter().chain(&derived).all(|object| stored.contains(object)) {
            self.writer.get_or_try_init(|| self.create()).await?;
        }
        Ok(pool)
    }

    async fn schema_template(&self) -> sqlx::Result<(SqlitePool, Vec<SchemaObject>, Vec<SchemaObject>)> {
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().in_memory(true)).await?;
        pool.execute(AssertSqlSafe([include_str!("database.sql"), self.persistent_schema].concat())).await?;
        let persistent = schema_objects(&pool).await?;
        pool.execute(self.derived_schema).await?;
        let derived = schema_objects(&pool).await?.into_iter().filter(|object| !persistent.contains(object)).collect();
        Ok((pool, persistent, derived))
    }

    async fn create(&self) -> sqlx::Result<SqlitePool> {
        fs_err::tokio::create_dir_all(self.path.parent().unwrap_or(&self.path)).await?;
        let options = SqliteConnectOptions::new().filename(&self.path).create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let mut file = SqliteConnection::connect_with(&options.clone().foreign_keys(false).pragma("legacy_alter_table", "ON")).await?;
        let mut transaction = file.begin_with("BEGIN IMMEDIATE").await?;
        let ((_, persistent, derived), stored) = (self.schema_template().await?, schema_objects(&mut *transaction).await?);
        let is_replaced = |table: &str| persistent.iter().any(|object| object.name == table && !stored.contains(object));
        let is_reset = derived.iter().any(|object| matches!(&*object.kind, "table" | "trigger") && !stored.contains(object));
        let is_left = |object: &SchemaObject| !is_replaced(&object.owner) && (persistent.contains(object) || !is_reset && derived.contains(object));
        let ours = stored.iter().filter(|object| persistent.iter().chain(&derived).any(|declared| declared.owner == object.owner));
        let changes = ours.filter(|object| !is_left(object)).map(|SchemaObject { kind, name, .. }| match &**kind {
            "table" if is_replaced(name) => format!("ALTER TABLE \"{name}\" RENAME TO \"{name}_replaced\";"),
            _ => format!("DROP {kind} IF EXISTS \"{name}\";"),
        });
        let declared = [&*changes.collect::<Vec<_>>().concat(), include_str!("database.sql"), self.persistent_schema, self.derived_schema].concat();
        transaction.execute(AssertSqlSafe(declared)).await?;
        let restored = sqlx::query_scalar::<_, String>(
            "
            SELECT format('INSERT OR REPLACE INTO \"%w\" (%s) SELECT %s FROM \"%w_replaced\"; DROP TABLE \"%w_replaced\";', owner, shared, shared, owner, owner) FROM (
                SELECT held.name AS owner, group_concat(format('\"%w\"', declared.name)) AS shared
                FROM sqlite_schema AS held JOIN pragma_table_xinfo(held.name) AS declared JOIN pragma_table_xinfo(held.name || '_replaced') AS replaced ON replaced.name = declared.name
                WHERE held.type = 'table' AND declared.hidden = 0 AND replaced.hidden = 0 GROUP BY held.name
            )
            ",
        );
        let restored = restored.fetch_all(&mut *transaction).await?.concat();
        transaction.execute(AssertSqlSafe(restored)).await?;
        transaction.commit().await?;
        file.close().await?;
        SqlitePoolOptions::new().max_connections(1).connect_with(options).await
    }

    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> {
        let ages = sqlx::query_as::<_, (String, u64)>("SELECT subject, age FROM retention").fetch_all(&self.reader().await?).await?;
        Ok(ages.into_iter().map(|(subject, age)| (subject, Duration::from_nanos(age))).collect())
    }

    pub async fn retain(&self, subject: &str, age: Duration) -> Result<(), StoreError> {
        let stated = sqlx::query("INSERT INTO retention (subject, age) VALUES (?, ?) ON CONFLICT (subject) DO UPDATE SET age = excluded.age");
        stated.bind(subject).bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).execute(self.writer().await?).await?;
        Ok(())
    }

    pub async fn pending<Item: DeserializeOwned + Send + Unpin + 'static>(&self, topic: &str, destination: Option<&str>) -> Result<Vec<Queued<Item>>, StoreError> {
        let pending = sqlx::query_as("SELECT sequence, destination, item FROM delivery WHERE topic = ?1 AND NOT settled AND (?2 IS NULL OR destination = ?2) ORDER BY sequence");
        Ok(pending.bind(topic).bind(destination).fetch_all(&self.reader().await?).await?)
    }

    pub async fn settle(&self, sequence: i64) -> Result<(), StoreError> {
        sqlx::query("UPDATE delivery SET settled = TRUE WHERE sequence = ?").bind(sequence).execute(self.writer().await?).await?;
        Ok(())
    }
}

async fn schema_objects(database: impl Executor<'_, Database = Sqlite>) -> sqlx::Result<Vec<SchemaObject>> {
    sqlx::query_as(
        "
        SELECT type AS kind, name, tbl_name AS owner, sql FROM sqlite_schema
        WHERE sql IS NOT NULL AND name <> 'sqlite_sequence' AND name NOT IN (SELECT name FROM pragma_table_list WHERE type = 'shadow')
        ",
    )
    .fetch_all(database)
    .await
}
