use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    pool: Option<SqlitePool>,
    writable: bool,
}

#[derive(Debug, sqlx::FromRow)]
pub struct AlertNotification {
    pub sequence: i64,
    pub delivery: String,
    pub payload: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("open monitoring store `{}`", path.display())]
    Open { path: PathBuf, source: sqlx::Error },
    #[error("the monitoring store is open for reading only")]
    ReadOnly,
    #[error("query the monitoring store")]
    Database(#[from] sqlx::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        let options = options(path)?.create_if_missing(true).auto_vacuum(SqliteAutoVacuum::Full).journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options).await.map_err(failed)?;
        sqlx::raw_sql(include_str!("storage.sql")).execute(&pool).await.map_err(failed)?;
        Ok(Self { pool: Some(pool), writable: true })
    }

    pub async fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        let failed = |source| StoreError::Open { path: path.to_owned(), source };
        match fs_err::tokio::metadata(path).await {
            Ok(_) => Ok(Self { pool: Some(SqlitePoolOptions::new().connect_with(options(path)?.read_only(true)).await.map_err(failed)?), writable: false }),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self { pool: None, writable: false }),
            Err(error) => Err(failed(error.into())),
        }
    }

    fn writer(&self) -> Result<&SqlitePool, StoreError> { self.pool.as_ref().filter(|_| self.writable).ok_or(StoreError::ReadOnly) }

    pub async fn record_alert(&self, identity: &str, through: Timestamp, firing: bool, payload: &str) -> Result<(), StoreError> {
        let mut transaction = self.writer()?.begin().await?;
        sqlx::query(
            "
            INSERT INTO alert_notification (identity, payload)
            SELECT ?1, ?4 WHERE ?3 <> ifnull((SELECT iif(through < ?2, firing, ?3) FROM alert_state WHERE identity = ?1), FALSE);
            INSERT INTO alert_state (identity, through, firing) VALUES (?1, ?2, ?3)
            ON CONFLICT (identity) DO UPDATE SET through = excluded.through, firing = excluded.firing WHERE excluded.through > through;
            ",
        )
        .bind(identity)
        .bind(nanoseconds(through))
        .bind(firing)
        .bind(payload)
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn pending_notification(&self, identity: &str) -> Result<Option<AlertNotification>, StoreError> {
        let Some(pool) = &self.pool else { return Ok(None) };
        Ok(sqlx::query_as("SELECT sequence, delivery, payload FROM alert_notification WHERE identity = ? ORDER BY sequence LIMIT 1").bind(identity).fetch_optional(pool).await?)
    }

    pub async fn acknowledge_notification(&self, sequence: i64) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM alert_notification WHERE sequence = ?").bind(sequence).execute(self.writer()?).await?;
        Ok(())
    }
}

fn options(path: &Path) -> Result<SqliteConnectOptions, StoreError> {
    let file = std::path::absolute(path).map_err(|source| StoreError::Open { path: path.to_owned(), source: source.into() })?;
    Ok(SqliteConnectOptions::new().filename(file))
}

fn nanoseconds(at: Timestamp) -> i64 {
    let nanos = at.as_nanosecond();
    i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX })
}
