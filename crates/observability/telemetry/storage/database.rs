use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sqlx::AssertSqlSafe;
use sqlx_sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::sync::OnceCell;

use super::StoreError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
    schema: &'static str,
    reader: Arc<OnceCell<SqlitePool>>,
    writer: Arc<OnceCell<SqlitePool>>,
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
    pub fn new(path: &Path, schema: &'static str) -> Self { Self { path: path.to_owned(), schema, reader: Arc::default(), writer: Arc::default() } }

    pub async fn reader(&self) -> Result<SqlitePool, StoreError> {
        let reader = match self.reader.get_or_try_init(async || self.stored().await.map_err(Some)?.ok_or(None)).await {
            Ok(stored) => Ok(stored.clone()),
            Err(None) => self.connect(1, SqliteConnectOptions::new().in_memory(true)).await,
            Err(Some(source)) => Err(source),
        };
        reader.map_err(|source| StoreError::Open { path: self.path.clone(), source })
    }

    pub async fn writer(&self) -> Result<&SqlitePool, StoreError> { self.writer.get_or_try_init(|| self.create()).await.map_err(|source| StoreError::Open { path: self.path.clone(), source }) }

    async fn stored(&self) -> sqlx::Result<Option<SqlitePool>> {
        const READ_ONLY: &str = "8";
        let file = std::path::absolute(&self.path)?;
        if !fs_err::tokio::try_exists(&file).await? {
            return Ok(None);
        }
        let open = || self.connect(10, SqliteConnectOptions::new().filename(&file).read_only(true));
        match open().await {
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some(READ_ONLY) => {
                self.writer.get_or_try_init(|| self.create()).await?;
                open().await.map(Some)
            }
            stored => stored.map(Some),
        }
    }

    async fn create(&self) -> sqlx::Result<SqlitePool> {
        let file = std::path::absolute(&self.path)?;
        fs_err::tokio::create_dir_all(file.parent().unwrap_or(&file)).await?;
        self.connect(1, SqliteConnectOptions::new().filename(file).create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal)).await
    }

    async fn connect(&self, connections: u32, options: SqliteConnectOptions) -> sqlx::Result<SqlitePool> {
        let pool = SqlitePoolOptions::new().max_connections(connections).connect_with(options).await?;
        sqlx::raw_sql(AssertSqlSafe([include_str!("database.sql"), self.schema].concat())).execute(&pool).await?;
        Ok(pool)
    }

    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> {
        let ages = sqlx::query_as::<_, (String, u64)>("SELECT subject, age FROM retention").fetch_all(&self.reader().await?).await?;
        Ok(ages.into_iter().map(|(subject, age)| (subject, Duration::from_nanos(age))).collect())
    }

    pub async fn retain(&self, subject: &str, age: Duration) -> Result<(), StoreError> {
        sqlx::query("UPDATE retention SET age = ? WHERE subject = ?").bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).bind(subject).execute(self.writer().await?).await?;
        Ok(())
    }

    pub async fn pending<Item: DeserializeOwned + Send + Unpin + 'static>(&self, topic: &str, destination: Option<&str>) -> Result<Vec<Queued<Item>>, StoreError> {
        let pending = sqlx::query_as("SELECT sequence, destination, item FROM delivery WHERE topic = ? AND destination = ifnull(?, destination) AND NOT settled ORDER BY sequence");
        Ok(pending.bind(topic).bind(destination).fetch_all(&self.reader().await?).await?)
    }

    pub async fn settle(&self, sequence: i64) -> Result<(), StoreError> {
        sqlx::query("UPDATE delivery SET settled = TRUE WHERE sequence = ?").bind(sequence).execute(self.writer().await?).await?;
        Ok(())
    }
}
