use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::{Transaction, types::Text};
use sqlx_sqlite::Sqlite;

use super::{StoreError, TelemetryStore, database::UnixNanos};
use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub age: Duration,
    pub bytes: Option<NonZero<u64>>,
    pub backlog: Option<NonZero<u64>> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> { self.database.retention().await }

    pub async fn retain(&self, signal: Signal, age: Duration, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        sqlx::query("UPDATE retention SET age = ? WHERE subject = ?").bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).bind(Text(signal)).execute(&mut *transaction).await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn apply_retention(&self, policy: impl IntoIterator<Item = (Signal, Retention)>, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        let count = |value: Option<NonZero<u64>>| value.map(|limit| i64::try_from(limit.get()).unwrap_or(i64::MAX));
        for (signal, Retention { age, bytes, backlog }) in policy {
            let age = i64::try_from(age.as_nanos()).unwrap_or(i64::MAX);
            let limits = sqlx::query(
                "
                UPDATE retention SET age = ?2 WHERE subject = ?1;
                UPDATE telemetry_limit SET bytes = ?3, backlog = ?4 WHERE signal = ?1;
                ",
            );
            limits.bind(Text(signal)).bind(age).bind(count(bytes)).bind(count(backlog)).execute(&mut *transaction).await?;
        }
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { Ok(expire_and_commit(self.indexed_writer().await?, now).await?) }
}

pub(super) async fn expire_history(transaction: &mut Transaction<'_, Sqlite>, now: Timestamp) -> sqlx::Result<()> {
    let expired = sqlx::query(
        "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT sequence FROM retention CROSS JOIN telemetry_batch AS batch ON signal = subject AND retention_start < ? - age
        );
        ",
    );
    expired.bind(UnixNanos::from(now)).execute(&mut **transaction).await?;
    let oldest = "
        DELETE FROM telemetry_batch WHERE sequence IN (
            SELECT (SELECT sequence FROM telemetry_batch WHERE signal = usage.signal ORDER BY retention_start, sequence LIMIT 1)
            FROM telemetry_usage AS usage JOIN telemetry_limit USING (signal) WHERE usage.bytes > telemetry_limit.bytes
        );
    ";
    let overflow = "
        UPDATE telemetry_delivery SET outcome = 'dropped' WHERE sequence IN (
            SELECT (SELECT sequence FROM telemetry_delivery WHERE (destination, signal) = (queue.destination, queue.signal) AND outcome IS NULL ORDER BY sequence LIMIT 1)
            FROM telemetry_limit CROSS JOIN telemetry_queue AS queue USING (signal) WHERE queue.bytes > capacity
        );
    ";
    for trim in [oldest, overflow] {
        while sqlx::query(trim).execute(&mut **transaction).await?.rows_affected() > 0 {}
    }
    Ok(())
}

pub(super) async fn expire_and_commit(mut transaction: Transaction<'_, Sqlite>, now: Timestamp) -> sqlx::Result<()> {
    expire_history(&mut transaction, now).await?;
    transaction.commit().await
}
