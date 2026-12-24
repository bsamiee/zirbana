use std::io::ErrorKind;
use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use super::StoreError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Database {
    readers: Option<SqlitePool>,
    writer: Option<SqlitePool>,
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
    pub async fn open(path: &Path, schema: &'static str) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let file = std::path::absolute(path).map_err(|source| failed(source.into()))?;
        fs_err::tokio::create_dir_all(file.parent().unwrap_or(&file)).await.map_err(|source| failed(source.into()))?;
        let options = SqliteConnectOptions::new().filename(file);
        let writable = options.clone().create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let writer = SqlitePoolOptions::new().max_connections(1).connect_with(writable).await.map_err(failed)?;
        sqlx::raw_sql(schema).execute(&writer).await.map_err(failed)?;
        Ok(Self { readers: Some(SqlitePool::connect_lazy_with(options.read_only(true))), writer: Some(writer) })
    }

    pub async fn open_read_only(path: &Path, schema: &'static str) -> Result<Self, StoreError> {
        const READ_ONLY: &str = "8";
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let file = match fs_err::tokio::canonicalize(path).await {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self { readers: None, writer: None }),
            Err(error) => return Err(failed(error.into())),
        };
        let readers = SqlitePool::connect_with(SqliteConnectOptions::new().filename(file).read_only(true)).await.map_err(failed)?;
        match sqlx::raw_sql(schema).execute(&readers).await {
            Ok(_) => Ok(Self { readers: Some(readers), writer: None }),
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some(READ_ONLY) => Ok(Self { readers: None, writer: None }),
            Err(source) => Err(failed(source)),
        }
    }

    #[must_use]
    pub const fn readers(&self) -> Option<&SqlitePool> { self.readers.as_ref() }

    pub fn writer(&self) -> Result<&SqlitePool, StoreError> { self.writer.as_ref().ok_or(StoreError::ReadOnly) }
}
