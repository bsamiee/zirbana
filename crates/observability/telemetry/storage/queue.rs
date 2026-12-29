use core::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Row, types::Text};
use sqlx_sqlite::SqliteRow;

use super::database::UnixNanos;
use super::queries::{QueryKind, Request, joined, named};
use super::retention::{expire_and_commit, expire_history};
use super::{StoreError, TelemetryStore};
use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueQuery {
    pub signal: Option<Signal>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Queues(pub Vec<QueueStatus>);

impl fmt::Display for Queues {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|queue| writeln!(out, "{queue}")) }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct QueueStatus {
    pub destination: String,
    pub signal: Signal,
    pub pending: u64,
    pub bytes: u64,
    pub dropped: u64,
    pub refused: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub attempted: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub available: Option<Timestamp>,
    pub failure: Option<String>,
}

impl fmt::Display for QueueStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&joined(" · ", [
            format!("{} {}", self.destination, self.signal),
            format!("{} pending ({} bytes), {} dropped, {} refused", self.pending, self.bytes, self.dropped, self.refused),
            named("oldest", self.oldest),
            named("attempted", self.attempted),
            named("available", self.available),
            self.failure.clone().unwrap_or_default(),
        ]))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn abandon(&self, destination: &str, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        sqlx::query(
            "UPDATE telemetry_delivery SET outcome = 'abandoned' WHERE destination = ?1 AND outcome IS NULL;
             UPDATE telemetry_queue SET owner = NULL, available = NULL, failure = NULL WHERE destination = ?1;",
        )
        .bind(destination)
        .execute(&mut *transaction)
        .await?;
        Ok(expire_and_commit(transaction, now).await?)
    }

    pub async fn replicate(&self, destination: &str, target: Option<&str>, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        expire_history(&mut transaction, now).await?;
        let change = match target {
            Some(target) => sqlx::query("INSERT INTO telemetry_replica VALUES (?, ?) ON CONFLICT (destination) DO UPDATE SET target = excluded.target WHERE target <> excluded.target")
                .bind(destination)
                .bind(target),
            None => sqlx::query("DELETE FROM telemetry_replica WHERE destination = ?").bind(destination),
        };
        if change.execute(&mut *transaction).await?.rows_affected() > 0 {
            let redirect = sqlx::query(
                "
                UPDATE telemetry_queue SET owner = NULL, available = NULL, failure = NULL WHERE destination = ?1;
                UPDATE telemetry_delivery SET outcome = 'abandoned' WHERE destination = ?1 AND history AND outcome IS NULL AND NOT ?2;
                DELETE FROM telemetry_delivery WHERE destination = ?1 AND replica AND outcome IS NOT NULL;
                UPDATE telemetry_delivery SET replica = ?2 WHERE destination = ?1 AND outcome IS NULL;
                WITH history AS MATERIALIZED (
                    SELECT batch.sequence, batch.signal, received, length(payload) AS bytes, capacity - coalesce(queue.bytes, 0) AS budget,
                           sum(length(payload)) OVER (PARTITION BY batch.signal ORDER BY received DESC, batch.sequence DESC) AS total
                    FROM telemetry_batch AS batch JOIN telemetry_limit USING (signal)
                    LEFT JOIN telemetry_queue AS queue ON queue.destination = ?1 AND queue.signal = batch.signal
                    WHERE ?2 AND NOT EXISTS (SELECT 1 FROM telemetry_delivery AS owed WHERE owed.destination = ?1 AND owed.batch = batch.sequence AND owed.replica)
                )
                INSERT INTO telemetry_delivery (batch, signal, destination, bytes, replica, history, outcome)
                SELECT sequence, signal, ?1, bytes, TRUE, TRUE, iif(total > budget, 'dropped', NULL) FROM history ORDER BY received, sequence;
                ",
            );
            redirect.bind(destination).bind(target.is_some()).execute(&mut *transaction).await?;
        }
        Ok(transaction.commit().await?)
    }
}

impl Request for QueueQuery {
    type Response = Queues;

    const KIND: QueryKind = QueryKind::Exports;

    async fn answer(&self, store: &TelemetryStore, _: Timestamp) -> Result<Queues, StoreError> {
        let queues = sqlx::query_as(
            "
            SELECT *, (
                SELECT min(received) FROM telemetry_delivery AS item JOIN telemetry_batch ON telemetry_batch.sequence = item.batch
                WHERE (item.destination, item.signal) = (queue.destination, queue.signal) AND item.outcome IS NULL
            ) AS oldest FROM telemetry_queue AS queue WHERE ?1 IS NULL OR signal = ?1 ORDER BY destination, signal
            ",
        );
        Ok(Queues(queues.bind(self.signal.map(Text)).fetch_all(&store.database.reader().await?).await?))
    }
}

impl FromRow<'_, SqliteRow> for QueueStatus {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let time = |name: &str| row.try_get::<Option<UnixNanos>, _>(name).map(|at| at.map(Timestamp::from));
        Ok(Self {
            destination: row.try_get("destination")?,
            signal: row.try_get::<Text<Signal>, _>("signal")?.0,
            pending: row.try_get("pending")?,
            bytes: row.try_get("bytes")?,
            dropped: row.try_get("dropped")?,
            refused: row.try_get("refused")?,
            oldest: time("oldest")?,
            attempted: time("attempted")?,
            available: time("available")?,
            failure: row.try_get("failure")?,
        })
    }
}
