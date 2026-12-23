use core::ops::RangeInclusive;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use crate::probes::{CheckResult, ProbeIdentity};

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

    // --- [CHECKS]

    pub async fn record_result(&self, probe: ProbeIdentity<'_>, result: &CheckResult) -> Result<(), StoreError> {
        sqlx::query("INSERT OR REPLACE INTO check_result (namespace, environment, name, location, started, failure) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
            .bind(probe.namespace)
            .bind(probe.environment)
            .bind(probe.name)
            .bind(probe.location)
            .bind(nanoseconds(result.started))
            .bind(&result.failure)
            .execute(self.writer()?)
            .await?;
        Ok(())
    }

    pub async fn delete_results_before(&self, oldest: Timestamp) -> Result<u64, StoreError> {
        Ok(sqlx::query("DELETE FROM check_result WHERE started < ?").bind(nanoseconds(oldest)).execute(self.writer()?).await?.rows_affected())
    }

    pub async fn check_results(&self, probe: ProbeIdentity<'_>, range: RangeInclusive<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
        let Some(pool) = &self.pool else { return Ok(Vec::new()) };
        let rows = sqlx::query_as::<_, (i64, Option<String>)>(
            "SELECT started, failure FROM check_result
             WHERE namespace = ?1 AND environment = ?2 AND name = ?3 AND location = ?4 AND started BETWEEN ?5 AND ?6 ORDER BY started",
        )
        .bind(probe.namespace)
        .bind(probe.environment)
        .bind(probe.name)
        .bind(probe.location)
        .bind(nanoseconds(*range.start()))
        .bind(nanoseconds(*range.end()))
        .fetch_all(pool)
        .await?;
        let result = |(started, failure): (i64, _)| Ok(CheckResult { started: Timestamp::from_nanosecond(started.into()).map_err(|source| sqlx::Error::Decode(source.into()))?, failure });
        rows.into_iter().map(result).collect()
    }

    // --- [ALERTS]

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
