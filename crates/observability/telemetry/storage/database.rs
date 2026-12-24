use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, SqlitePool};

use super::StoreError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Database {
    pub readers: SqlitePool,
    writer: Option<SqlitePool>,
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
    pub async fn open(path: &Path, schema: &str) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let file = std::path::absolute(path).map_err(|source| failed(source.into()))?;
        fs_err::tokio::create_dir_all(file.parent().unwrap_or(&file)).await.map_err(|source| failed(source.into()))?;
        let options = SqliteConnectOptions::new().filename(file);
        let writable = options.clone().create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let writer = SqlitePoolOptions::new().max_connections(1).connect_with(writable).await.map_err(failed)?;
        sqlx::raw_sql(AssertSqlSafe(definition(schema))).execute(&writer).await.map_err(failed)?;
        Ok(Self { readers: SqlitePool::connect_lazy_with(options.read_only(true)), writer: Some(writer) })
    }

    pub async fn open_read_only(path: &Path, schema: &str) -> Result<Self, StoreError> {
        const READ_ONLY: &str = "8";
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let definition = definition(schema);
        if fs_err::tokio::try_exists(path).await.map_err(|source| failed(source.into()))? {
            let readers = SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true)).await.map_err(failed)?;
            match sqlx::raw_sql(AssertSqlSafe(definition.clone())).execute(&readers).await {
                Ok(_) => return Ok(Self { readers, writer: None }),
                Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some(READ_ONLY) => {}
                Err(source) => return Err(failed(source)),
            }
        }
        let empty = SqlitePoolOptions::new().after_connect(move |connection, _| {
            let definition = AssertSqlSafe(definition.clone());
            Box::pin(async move { sqlx::raw_sql(definition).execute(connection).await.map(drop) })
        });
        Ok(Self { readers: empty.connect_lazy_with(SqliteConnectOptions::new().in_memory(true)), writer: None })
    }

    pub fn writer(&self) -> Result<&SqlitePool, StoreError> { self.writer.as_ref().ok_or(StoreError::ReadOnly) }

    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> {
        let ages = sqlx::query_as::<_, (String, u64)>("SELECT subject, age FROM retention").fetch_all(&self.readers).await?;
        Ok(ages.into_iter().map(|(subject, age)| (subject, Duration::from_nanos(age))).collect())
    }

    pub async fn retain(&self, subject: &str, age: Duration) -> Result<(), StoreError> {
        sqlx::query("UPDATE retention SET age = ? WHERE subject = ?").bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).bind(subject).execute(self.writer()?).await?;
        Ok(())
    }

    pub async fn pending<Item: DeserializeOwned + Send + Unpin + 'static>(&self, topic: &str, destination: Option<&str>) -> Result<Vec<Queued<Item>>, StoreError> {
        let pending = sqlx::query_as("SELECT sequence, destination, item FROM delivery WHERE topic = ? AND destination = ifnull(?, destination) AND NOT settled ORDER BY sequence");
        Ok(pending.bind(topic).bind(destination).fetch_all(&self.readers).await?)
    }

    pub async fn settle(&self, sequence: i64) -> Result<(), StoreError> {
        sqlx::query("UPDATE delivery SET settled = TRUE WHERE sequence = ?").bind(sequence).execute(self.writer()?).await?;
        Ok(())
    }
}

fn definition(schema: &str) -> String { [include_str!("database.sql"), schema].concat() }
