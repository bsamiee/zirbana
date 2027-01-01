use core::{num::NonZero, str::FromStr, time::Duration};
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
    pub async fn retention<Subject: FromStr + Ord>(&self) -> Result<BTreeMap<Subject, Retention>, StoreError> {
        let limits = sqlx::query_as::<_, (String, u64, Option<NonZero<u64>>, Option<NonZero<u64>>)>("select subject, age, bytes, backlog from retention").fetch_all(&self.reader().await?).await?;
        Ok(limits.into_iter().filter_map(|(subject, age, bytes, backlog)| Some((subject.parse().ok()?, Retention { age: Duration::from_nanos(age), bytes, backlog }))).collect())
    }
}

impl TelemetryStore {
    pub async fn retention(&self) -> Result<BTreeMap<Signal, Retention>, StoreError> { self.database.retention().await }

    pub async fn apply_retention(&self, policy: impl IntoIterator<Item = (Signal, Retention)>, now: Timestamp) -> Result<(), StoreError> {
        let policy = policy.into_iter().map(|(signal, Retention { age, bytes, backlog })| {
            let [bytes, backlog] = [bytes, backlog].map(|limit| limit.map(|limit| limit.get().min(i64::MAX.cast_unsigned())));
            (signal, i64::try_from(age.as_nanos()).unwrap_or(i64::MAX), bytes, backlog)
        });
        let policy = policy.collect::<Vec<_>>();
        let mut transaction = self.begin().await?;
        let upsert = sqlx::query(
            "
            insert into retention (subject, age, bytes, backlog) select value ->> 0, value ->> 1, value ->> 2, value ->> 3 from json_each(?) where true
            on conflict (subject) do update set age = excluded.age, bytes = excluded.bytes, backlog = excluded.backlog
            ",
        );
        upsert.bind(Json(policy)).execute(&mut *transaction).await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn expire(&self, now: Timestamp) -> Result<(), StoreError> { Ok(expire_and_commit(self.begin().await?, now).await?) }
}

pub(super) async fn expire_and_commit(mut transaction: Transaction<'_, Sqlite>, now: Timestamp) -> sqlx::Result<()> {
    let expiry = sqlx::query(
        "
        delete from telemetry_batch where sequence in (select sequence from retention cross join telemetry_batch on signal = subject and refreshed < ?1 - age);
        update telemetry_delivery set outcome = 'dropped' where (batch, destination) in (
            select batch, destination from (
                select batch, destination, signal, sum(bytes) over (partition by destination, signal order by batch desc) as total from telemetry_delivery where outcome is null
            ) join retention on subject = signal where total > ifnull(backlog, 256 << 20)
        );
        with recursive surplus (signal, refreshed, sequence, excess) as (
            select subject, -1 << 63, 0, used - bytes from retention where used > bytes
            union all
            select batch.signal, batch.refreshed, batch.sequence, excess - length(payload) from surplus cross join telemetry_batch as batch on batch.sequence = (
                select sequence from telemetry_batch as next where next.signal = surplus.signal and (next.refreshed, next.sequence) > (surplus.refreshed, surplus.sequence)
                order by next.refreshed, next.sequence limit 1
            ) where excess > 0
        )
        delete from telemetry_batch where sequence in (select sequence from surplus);
        delete from telemetry_exception where latest_batch < ifnull((select min(sequence) from telemetry_batch), 1 << 62);
        ",
    );
    expiry.bind(UnixNanos::from(now)).execute(&mut *transaction).await?;
    transaction.commit().await
}
