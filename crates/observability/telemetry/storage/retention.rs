use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::Transaction;
use sqlx::types::{Json, Text};
use sqlx_sqlite::Sqlite;
use strum::VariantArray;

use super::{StoreError, TelemetryStore, database::UnixNanos};
use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub age: Duration,
    pub bytes: Option<NonZero<u64>> = None,
    pub backlog: Option<NonZero<u64>> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn retention(&self) -> Result<BTreeMap<Signal, Retention>, StoreError> {
        let limits = sqlx::query_as::<_, (Text<Signal>, u64, Option<u64>, Option<u64>)>("SELECT subject, age, bytes, backlog FROM retention WHERE subject IN (SELECT value FROM json_each(?))");
        let limits = limits.bind(Json(Signal::VARIANTS)).fetch_all(&self.database.reader().await?).await?;
        let limits = limits.into_iter().map(|(Text(signal), age, bytes, backlog)| {
            let [bytes, backlog] = [bytes, backlog].map(|limit| limit.and_then(NonZero::new));
            (signal, Retention { age: Duration::from_nanos(age), bytes, backlog })
        });
        Ok(limits.collect())
    }

    pub async fn apply_retention(&self, policy: impl IntoIterator<Item = (Signal, Retention)>, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        let count = |value: Option<NonZero<u64>>| value.map(|limit| i64::try_from(limit.get()).unwrap_or(i64::MAX));
        for (signal, Retention { age, bytes, backlog }) in policy {
            let age = i64::try_from(age.as_nanos()).unwrap_or(i64::MAX);
            let limits = sqlx::query("UPDATE retention SET age = ?2, bytes = ?3, backlog = ?4 WHERE subject = ?1");
            limits.bind(Text(signal)).bind(age).bind(count(bytes)).bind(count(backlog)).execute(&mut *transaction).await?;
        }
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { Ok(expire_and_commit(self.indexed_writer().await?, now).await?) }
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
