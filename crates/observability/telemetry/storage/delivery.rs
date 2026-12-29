use core::time::Duration;
use std::error::Report;

use futures::future::join_all;
use jiff::Timestamp;
use prost::bytes::Bytes;
use serde::{Serialize, Serializer};
use sqlx::Row;
use sqlx::types::Text;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

use super::{StoreError, TelemetryStore, UnixNanos, content};
use crate::Protocol;
use crate::export::{BatchReceipt, Delivery, DeliveryError, Destinations, Disposition, OtlpExporter};
use crate::signals::{Batch, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Default, Serialize)]
pub struct Export {
    pub accepted: u64,
    pub pending: u64,
    pub warnings: Vec<String>,
    pub refused: Vec<RefusedBatch>,
    pub failures: Vec<ExportFailure>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct RefusedBatch {
    pub sequence: i64,
    pub signal: Signal,
    pub records: u64,
    pub reason: String,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct ExportFailure {
    pub signal: Signal,
    #[serde(serialize_with = "error_text")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub error: DeliveryError,
}

impl Export {
    #[must_use]
    pub const fn is_complete(&self) -> bool { self.pending == 0 && self.refused.is_empty() && self.failures.is_empty() }

    fn and(mut self, other: Self) -> Self {
        self.accepted += other.accepted;
        self.warnings.extend(other.warnings);
        self.refused.extend(other.refused);
        self.failures.extend(other.failures);
        self
    }

    async fn transmit(&mut self, store: &TelemetryStore, exporter: &OtlpExporter, signal: Signal, sequence: i64) -> Result<(&'static str, Option<String>), DeliveryError> {
        let queued = sqlx::query(
            "SELECT batch, identity, payload, coalesce(origin, received) AS origin, iif(history, received, NULL) AS original FROM telemetry_delivery AS item \
                JOIN telemetry_batch ON telemetry_batch.sequence = batch WHERE item.sequence = ? AND outcome IS NULL",
        );
        let row = queued.bind(sequence).fetch_optional(&store.database.reader().await?).await.map_err(StoreError::from)?;
        let Some(row) = row else { return Ok(("dropped", None)) };
        let batch = row.try_get("batch").map_err(StoreError::from)?;
        let identity = row.try_get::<Option<String>, _>("identity").map_err(StoreError::from)?;
        let origin = row.try_get::<UnixNanos, _>("origin").map_err(StoreError::from)?.into();
        let history = row.try_get::<Option<UnixNanos>, _>("original").map_err(StoreError::from)?.map(Timestamp::from);
        let payload = spawn_blocking(move || content(&row)).await.map_err(std::io::Error::from)?.map_err(StoreError::from)?;
        let payload = Bytes::from(payload);
        let rejection = |records, reason| RefusedBatch { sequence: batch, signal, records, reason };
        let receipt = BatchReceipt { identity: identity.as_deref(), origin, history };
        let refusal = match exporter.forward_batch(signal, payload.clone(), Some(receipt)).await {
            Ok(Delivery::Accepted { warning }) => {
                self.accepted += 1;
                self.warnings.extend(warning);
                None
            }
            Ok(Delivery::Rejected { records, reason }) => Some(rejection(records, reason)),
            Err(error) if error.disposition() == Disposition::Refused => {
                let records = Batch::decode(signal, Protocol::HttpProtobuf, &payload).map_or(0, |held| held.record_count() as u64);
                Some(rejection(records, Report::new(error).to_string()))
            }
            Err(error) => return Err(error),
        };
        Ok(match refusal {
            Some(refused) => {
                let reason = refused.reason.clone();
                self.refused.push(refused);
                ("refused", Some(reason))
            }
            None => ("accepted", None),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp) -> Result<Export, StoreError> { self.deliver_while(exporter, destination, now, &|| true).await }

    pub(crate) async fn deliver_while(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp, running: &(dyn Fn() -> bool + Sync)) -> Result<Export, StoreError> {
        let reader = self.database.reader().await?;
        let queued = sqlx::query_as::<_, (Text<Signal>, u64)>("SELECT signal, pending FROM telemetry_queue WHERE destination = ? AND pending > 0");
        let active = queued.bind(destination).fetch_all(&reader).await?;
        if !active.is_empty() {
            self.expire(now).await?;
        }
        let signals = active.into_iter().map(|(Text(signal), count)| self.deliver_signal(exporter, destination, signal, count, now, running));
        let sent = join_all(signals).await.into_iter().fold(Export::default(), Export::and);
        let pending = sqlx::query_scalar("SELECT coalesce(sum(pending), 0) FROM telemetry_queue WHERE destination = ?").bind(destination).fetch_one(&reader).await?;
        Ok(Export { pending, ..sent })
    }

    async fn deliver_signal(&self, exporter: &OtlpExporter, destination: &str, signal: Signal, count: u64, now: Timestamp, running: &(dyn Fn() -> bool + Sync)) -> Export {
        let mut export = Export::default();
        let started = Instant::now();
        let clock = || now.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let within = match exporter.timeout(signal) {
            Duration::MAX => Destinations::default().timeout,
            timeout => timeout,
        };
        let sending = async {
            for _ in (0..count.min(128)).take_while(|_| running()) {
                let (owner, began) = (Text(Uuid::now_v7()), clock());
                let lease = began.saturating_add(within.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX);
                let claim = sqlx::query_scalar::<_, i64>(
                    "
                    UPDATE telemetry_queue SET owner = ?1, attempted = ?2, available = ?3
                    WHERE destination = ?4 AND signal = ?5 AND pending > 0 AND (available IS NULL OR available <= ?2)
                    RETURNING (SELECT sequence FROM telemetry_delivery WHERE destination = ?4 AND signal = ?5 AND outcome IS NULL ORDER BY sequence LIMIT 1)
                    ",
                );
                let writer = self.database.writer().await?;
                let claimed =
                    claim.bind(owner).bind(UnixNanos::from(began)).bind(UnixNanos::from(lease)).bind(destination).bind(Text(signal)).fetch_optional(writer).await.map_err(StoreError::from)?;
                let Some(sequence) = claimed else { break };
                let transmission = export.transmit(self, exporter, signal, sequence);
                let result = timeout(within, transmission).await.unwrap_or_else(|elapsed| Err(elapsed.into()));
                let (outcome, message, available) = match &result {
                    Ok((status, message)) => (Some(*status), message.clone(), None),
                    Err(error) => {
                        let after = match error.disposition() {
                            Disposition::Retryable { after } => after,
                            Disposition::Refused | Disposition::Waiting => Duration::ZERO,
                        };
                        let retry = clock().saturating_add(after).unwrap_or(Timestamp::MAX);
                        (None, Some(Report::new(error).to_string()), Some(UnixNanos::from(retry)))
                    }
                };
                let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await.map_err(StoreError::from)?;
                let complete = sqlx::query(
                    "
                    UPDATE telemetry_delivery SET outcome = ?1 WHERE sequence = ?2 AND outcome IS NULL AND ?1 IS NOT NULL
                        AND EXISTS (SELECT 1 FROM telemetry_queue WHERE (destination, signal, owner) = (?3, ?4, ?5));
                    UPDATE telemetry_queue SET owner = NULL, available = ?6, failure = ?7 WHERE (destination, signal, owner) = (?3, ?4, ?5);
                    ",
                );
                let settled =
                    complete.bind(outcome).bind(sequence).bind(destination).bind(Text(signal)).bind(owner).bind(available).bind(message).execute(&mut *transaction).await.map_err(StoreError::from)?;
                transaction.commit().await.map_err(StoreError::from)?;
                result?;
                (settled.rows_affected() == 2).then_some(()).ok_or(StoreError::Displaced { sequence })?;
            }
            Ok::<_, DeliveryError>(())
        };
        let sent = sending.await;
        export.failures.extend(sent.err().map(|error| ExportFailure { signal, error }));
        export
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
