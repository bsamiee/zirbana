use std::error::Report;

use jiff::Timestamp;
use serde::{Serialize, Serializer};
use sqlx::types::Text;
use strum::VariantArray;

use super::database::UnixNanos;
use super::{StoreError, TelemetryStore};
use crate::export::{Delivery, DeliveryError, OtlpExporter};
use crate::signals::{Batch, Encoding, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
pub struct Export {
    pub accepted: u64,
    pub pending: u64,
    pub lost: u64,
    pub warnings: Vec<String>,
    pub refused: Vec<RefusedBatch>,
    pub failures: Vec<ExportFailure>,
}

#[derive(Debug, Serialize)]
pub struct RefusedBatch {
    pub sequence: i64,
    pub signal: Signal,
    pub records: u64,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct ExportFailure {
    pub signal: Signal,
    #[serde(serialize_with = "error_text")]
    pub error: DeliveryError,
}

impl Export {
    #[must_use]
    pub const fn is_complete(&self) -> bool { self.lost == 0 && self.refused.is_empty() && self.failures.is_empty() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str) -> Result<Export, StoreError> {
        let writer = self.database.writer()?;
        let missing = sqlx::query("DELETE FROM telemetry_export WHERE destination = ? AND settled IS NULL AND batch NOT IN (SELECT sequence FROM telemetry_batch)");
        let mut export = Export { lost: missing.bind(destination).execute(writer).await?.rows_affected(), ..Export::default() };
        for &signal in Signal::VARIANTS {
            while let Some((sequence, batch)) = self.next_export(destination, signal).await? {
                match exporter.send(&batch).await {
                    Ok(Delivery::Accepted { warning }) => {
                        export.accepted += 1;
                        export.warnings.extend(warning);
                    }
                    Ok(Delivery::Rejected { records, reason }) => export.refused.push(RefusedBatch { sequence, signal, records, reason }),
                    Err(error) if error.refuses_batch() => export.refused.push(RefusedBatch { sequence, signal, records: batch.record_count() as u64, reason: Report::new(error).to_string() }),
                    Err(error) => {
                        export.failures.push(ExportFailure { signal, error });
                        break;
                    }
                }
                let settled = sqlx::query("UPDATE telemetry_export SET settled = ? WHERE (batch, destination) = (?, ?)");
                settled.bind(UnixNanos::from(Timestamp::now())).bind(sequence).bind(destination).execute(writer).await?;
            }
        }
        let pending = sqlx::query_scalar("SELECT count(*) FROM telemetry_export WHERE destination = ? AND settled IS NULL").bind(destination).fetch_one(writer).await?;
        Ok(Export { pending, ..export })
    }

    async fn next_export(&self, destination: &str, signal: Signal) -> Result<Option<(i64, Batch)>, StoreError> {
        let next = sqlx::query_as::<_, (i64, Vec<u8>)>(
            "
            SELECT batch.sequence, batch.payload
            FROM telemetry_export AS export JOIN telemetry_batch AS batch ON batch.sequence = export.batch
            WHERE export.destination = ? AND export.signal = ? AND export.settled IS NULL ORDER BY export.batch LIMIT 1
            ",
        );
        let next = next.bind(destination).bind(Text(signal)).fetch_optional(self.database.writer()?).await?;
        Ok(next.map(|(sequence, payload)| Batch::decode(signal, Encoding::Protobuf, &payload).map(|batch| (sequence, batch))).transpose().map_err(sqlx::Error::Decode)?)
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
