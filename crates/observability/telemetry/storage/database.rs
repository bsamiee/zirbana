use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, Connection, Executor};
use sqlx_sqlite::{Sqlite, SqliteAutoVacuum, SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::sync::OnceCell;

use super::StoreError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
    kept: &'static str,
    derived: &'static str,
    reader: Arc<OnceCell<SqlitePool>>,
    writer: Arc<OnceCell<SqlitePool>>,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct Object {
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
    pub fn new(path: &Path, kept: &'static str) -> Self { Self { path: path.to_owned(), kept, derived: "", reader: Arc::default(), writer: Arc::default() } }

    #[must_use]
    pub fn deriving(self, derived: &'static str) -> Self { Self { derived, ..self } }

    pub async fn reader(&self) -> Result<SqlitePool, StoreError> {
        let reader = match self.reader.get_or_try_init(async || self.stored().await.map_err(Some)?.ok_or(None)).await {
            Ok(stored) => Ok(stored.clone()),
            Err(None) => self.empty().await.map(|(empty, ..)| empty),
            Err(Some(source)) => Err(source),
        };
        reader.map_err(|error| StoreError::Open { path: self.path.clone(), error })
    }

    pub async fn writer(&self) -> Result<&SqlitePool, StoreError> { self.writer.get_or_try_init(|| self.create()).await.map_err(|error| StoreError::Open { path: self.path.clone(), error }) }

    async fn stored(&self) -> sqlx::Result<Option<SqlitePool>> {
        let file = std::path::absolute(&self.path)?;
        if !fs_err::tokio::try_exists(&file).await? {
            return Ok(None);
        }
        let pool = SqlitePoolOptions::new().connect_with(SqliteConnectOptions::new().filename(file).read_only(true)).await?;
        let ((_, kept, derived), stored) = (self.empty().await?, objects(&pool).await?);
        if !kept.iter().chain(&derived).all(|object| stored.contains(object)) {
            self.writer.get_or_try_init(|| self.create()).await?;
        }
        Ok(Some(pool))
    }

    async fn empty(&self) -> sqlx::Result<(SqlitePool, Vec<Object>, Vec<Object>)> {
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().in_memory(true)).await?;
        pool.execute(AssertSqlSafe([include_str!("database.sql"), self.kept].concat())).await?;
        let kept = objects(&pool).await?;
        pool.execute(self.derived).await?;
        let derived = objects(&pool).await?.into_iter().filter(|object| !kept.contains(object)).collect();
        Ok((pool, kept, derived))
    }

    async fn create(&self) -> sqlx::Result<SqlitePool> {
        let file = std::path::absolute(&self.path)?;
        fs_err::tokio::create_dir_all(file.parent().unwrap_or(&file)).await?;
        let options = SqliteConnectOptions::new().filename(file).create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        self.declare(&options).await?;
        SqlitePoolOptions::new().max_connections(1).connect_with(options).await
    }

    async fn declare(&self, options: &SqliteConnectOptions) -> sqlx::Result<()> {
        let (_, kept, derived) = self.empty().await?;
        let mut file = SqliteConnection::connect_with(&options.clone().foreign_keys(false).pragma("legacy_alter_table", "ON")).await?;
        let mut transaction = file.begin_with("BEGIN IMMEDIATE").await?;
        let stored = objects(&mut *transaction).await?;
        let is_declared = |object: &Object| kept.contains(object) || derived.contains(object);
        let is_reset = derived.iter().any(|object| matches!(&*object.kind, "table" | "trigger") && !stored.contains(object));
        let tables = |declared: &[Object], is_replaced: &dyn Fn(&Object) -> bool| {
            let named = stored.iter().filter(|object| object.kind == "table" && is_replaced(object) && declared.iter().any(|table| table.name == object.name));
            named.map(|table| table.name.clone()).collect::<Vec<_>>()
        };
        let (forgotten, replaced) = (tables(&derived, &|_| is_reset), tables(&kept, &|table| !is_declared(table)));
        let is_ours = |object: &Object| kept.iter().chain(&derived).any(|declared| declared.owner == object.owner);
        let others = stored.iter().filter(|object| object.kind != "table" && is_ours(object) && (!is_declared(object) || replaced.contains(&object.owner)));
        let others = others.map(|Object { kind, name, .. }| format!("DROP {kind} \"{name}\";"));
        let forgotten = forgotten.iter().map(|table| format!("DROP TABLE \"{table}\";"));
        let renamed = replaced.iter().map(|table| format!("ALTER TABLE \"{table}\" RENAME TO \"{table}_replaced\";"));
        transaction.execute(AssertSqlSafe(others.chain(forgotten).chain(renamed).collect::<String>())).await?;
        transaction.execute(AssertSqlSafe([include_str!("database.sql"), self.kept, self.derived].concat())).await?;
        for table in replaced {
            let shared = sqlx::query_scalar::<_, String>(
                "
                SELECT group_concat(format('\"%w\"', name)) FROM pragma_table_xinfo(?1) AS declared JOIN pragma_table_xinfo(?1 || '_replaced') AS replaced USING (name)
                WHERE declared.hidden = 0 AND replaced.hidden = 0
                ",
            );
            let shared = shared.bind(&table).fetch_one(&mut *transaction).await?;
            transaction.execute(AssertSqlSafe(format!("INSERT OR REPLACE INTO \"{table}\" ({shared}) SELECT {shared} FROM \"{table}_replaced\"; DROP TABLE \"{table}_replaced\";"))).await?;
        }
        transaction.commit().await?;
        file.close().await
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

async fn objects(database: impl Executor<'_, Database = Sqlite>) -> sqlx::Result<Vec<Object>> {
    sqlx::query_as(
        "
        SELECT type AS kind, name, tbl_name AS owner, sql FROM sqlite_schema
        WHERE sql IS NOT NULL AND name <> 'sqlite_sequence' AND name NOT IN (SELECT name FROM pragma_table_list WHERE type = 'shadow')
        ",
    )
    .fetch_all(database)
    .await
}
