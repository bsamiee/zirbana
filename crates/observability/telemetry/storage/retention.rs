use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::{Transaction, types::Json};
use sqlx_sqlite::Sqlite;

use super::database::{Database, UnixNanos};
use super::{StoreError, TelemetryStore};
use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub age: Duration,
    pub bytes: Option<NonZero<u64>> = None,
    pub backlog: Option<NonZero<u64>> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Database {
    pub async fn retention(&self) -> Result<BTreeMap<String, Retention>, StoreError> {
        let limits = sqlx::query_as::<_, (String, u64, Option<NonZero<u64>>, Option<NonZero<u64>>)>("SELECT subject, age, bytes, backlog FROM retention").fetch_all(&self.reader().await?).await?;
        Ok(limits.into_iter().map(|(subject, age, bytes, backlog)| (subject, Retention { age: Duration::from_nanos(age), bytes, backlog })).collect())
    }
}

impl TelemetryStore {
    pub async fn retention(&self) -> Result<BTreeMap<Signal, Retention>, StoreError> {
        Ok(self.database.retention().await?.into_iter().filter_map(|(subject, limits)| Some((subject.parse().ok()?, limits))).collect())
    }

    pub async fn apply_retention(&self, policy: impl IntoIterator<Item = (Signal, Retention)>, now: Timestamp) -> Result<(), StoreError> {
        let policy = policy.into_iter().map(|(signal, Retention { age, bytes, backlog })| {
            let [bytes, backlog] = [bytes, backlog].map(|limit| limit.map(|limit| limit.get().min(i64::MAX.cast_unsigned())));
            (signal, i64::try_from(age.as_nanos()).unwrap_or(i64::MAX), bytes, backlog)
        });
        let policy = policy.collect::<Vec<_>>();
        let mut transaction = self.begin().await?;
        let upsert = "INSERT OR REPLACE INTO retention (subject, age, bytes, backlog) SELECT value ->> 0, value ->> 1, value ->> 2, value ->> 3 FROM json_each(?)";
        sqlx::query(upsert).bind(Json(policy)).execute(&mut *transaction).await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { Ok(expire_and_commit(self.begin().await?, now).await?) }
}

pub(super) async fn expire_and_commit(mut transaction: Transaction<'_, Sqlite>, now: Timestamp) -> sqlx::Result<()> {
    let expiry = sqlx::query(
        "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT sequence FROM retention CROSS JOIN telemetry_batch AS batch ON signal = subject AND retention_start < ?1 - age
        );
        UPDATE telemetry_delivery SET outcome = 'dropped' WHERE sequence IN (
            SELECT sequence FROM (
                SELECT sequence, signal, sum(bytes) OVER (PARTITION BY destination, signal ORDER BY sequence DESC) AS total FROM telemetry_delivery WHERE outcome IS NULL
            ) JOIN retention ON subject = signal WHERE total > ifnull(backlog, 256 << 20)
        );
        ",
    );
    expiry.bind(UnixNanos::from(now)).execute(&mut *transaction).await?;
    let oldest = "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT (SELECT sequence FROM telemetry_batch WHERE signal = usage.signal ORDER BY retention_start, sequence LIMIT 1)
            FROM telemetry_usage AS usage JOIN retention ON subject = usage.signal WHERE usage.bytes > retention.bytes
        )
    ";
    while sqlx::query(oldest).execute(&mut *transaction).await?.rows_affected() > 0 {}
    transaction.commit().await
}
