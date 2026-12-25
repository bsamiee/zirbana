use std::error::Report;

use flate2::bufread::ZlibDecoder;
use futures::future::join_all;
use prost::bytes::Bytes;
use serde::{Serialize, Serializer};
use strum::VariantArray;

use super::{Queued, StoreError, TelemetryStore};
use crate::export::{Delivery, DeliveryError, OtlpExporter};
use crate::signals::{Batch, Protocol, Signal, read};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
pub struct Export {
    pub accepted: u64,
    pub pending: u64,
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
    pub const fn is_complete(&self) -> bool { self.refused.is_empty() && self.failures.is_empty() }

    fn and(mut self, other: Self) -> Self {
        self.accepted += other.accepted;
        self.pending += other.pending;
        self.warnings.extend(other.warnings);
        self.refused.extend(other.refused);
        self.failures.extend(other.failures);
        self
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str) -> Result<Export, StoreError> {
        let owed = self.database.pending::<(Signal, i64)>("telemetry", Some(destination)).await?;
        let signals = Signal::VARIANTS.iter().map(|&signal| self.deliver_signal(exporter, signal, owed.iter().filter(|queued| queued.item.0 == signal).collect()));
        join_all(signals).await.into_iter().try_fold(Export::default(), |export, delivered| Ok(export.and(delivered?)))
    }

    async fn deliver_signal(&self, exporter: &OtlpExporter, signal: Signal, owed: Vec<&Queued<(Signal, i64)>>) -> Result<Export, StoreError> {
        let (reader, mut export) = (self.database.reader().await?, Export::default());
        for (left, &Queued { sequence, item: (_, batch), .. }) in (1..=owed.len() as u64).rev().zip(owed) {
            let stored = sqlx::query_scalar::<_, Vec<u8>>("SELECT payload FROM telemetry_batch WHERE sequence = ?").bind(batch).fetch_optional(&reader).await?;
            let Some(stored) = stored else { continue };
            let payload = Bytes::from(read(ZlibDecoder::new(stored.as_slice())).map_err(sqlx::Error::Io)?);
            let refused = |records, reason| RefusedBatch { sequence: batch, signal, records, reason };
            match exporter.forward(signal, payload.clone()).await {
                Ok(Delivery::Accepted { warning }) => {
                    export.accepted += 1;
                    export.warnings.extend(warning);
                }
                Ok(Delivery::Rejected { records, reason }) => export.refused.push(refused(records, reason)),
                Err(error) if error.refuses_batch() => {
                    let records = Batch::decode(signal, Protocol::HttpProtobuf, &payload).map_or(0, |held| held.record_count() as u64);
                    export.refused.push(refused(records, Report::new(error).to_string()));
                }
                Err(error) => {
                    export.pending = left;
                    export.failures.push(ExportFailure { signal, error });
                    break;
                }
            }
            self.database.settle(sequence).await?;
        }
        Ok(export)
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
