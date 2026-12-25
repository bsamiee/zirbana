use std::error::Report;

use futures::future::join_all;
use jiff::Timestamp;
use prost::bytes::Bytes;
use serde::{Serialize, Serializer};
use strum::VariantArray;

use super::{Queued, StoreError, TelemetryStore, content};
use crate::export::{Delivery, DeliveryError, Disposition, OtlpExporter};
use crate::protocol::Protocol;
use crate::signals::{Batch, Signal};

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
    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str, now: Timestamp) -> Result<Export, StoreError> {
        let owed = self.database.pending::<(Signal, i64)>("telemetry", Some(destination)).await?;
        let signals = Signal::VARIANTS.iter().filter_map(|&signal| {
            let owed = owed.iter().filter(|queued| queued.item.0 == signal).collect::<Vec<_>>();
            (!owed.is_empty()).then(|| self.deliver_signal(exporter, signal, owed, now))
        });
        Ok(join_all(signals).await.into_iter().fold(Export::default(), Export::and))
    }

    async fn deliver_signal(&self, exporter: &OtlpExporter, signal: Signal, owed: Vec<&Queued<(Signal, i64)>>, now: Timestamp) -> Export {
        let mut export = Export::default();
        for (left, queued) in (1..=owed.len() as u64).rev().zip(owed) {
            if let Err(error) = self.deliver_batch(exporter, queued, &mut export).await {
                export.pending = left;
                export.failures.push(ExportFailure { signal, error });
                break;
            }
        }
        export.failures.extend(self.expire(now).await.err().map(|error| ExportFailure { signal, error: error.into() }));
        export
    }

    async fn deliver_batch(&self, exporter: &OtlpExporter, &Queued { sequence, item: (signal, batch), .. }: &Queued<(Signal, i64)>, export: &mut Export) -> Result<(), DeliveryError> {
        let Some(payload) = self.payload(batch).await? else { return Ok(()) };
        let refused = |records, reason| RefusedBatch { sequence: batch, signal, records, reason };
        match exporter.forward(signal, payload.clone()).await {
            Ok(Delivery::Accepted { warning }) => {
                export.accepted += 1;
                export.warnings.extend(warning);
            }
            Ok(Delivery::Rejected { records, reason }) => export.refused.push(refused(records, reason)),
            Err(error) if error.disposition() == Disposition::Refused => {
                let records = Batch::decode(signal, Protocol::HttpProtobuf, &payload).map_or(0, |held| held.record_count() as u64);
                export.refused.push(refused(records, Report::new(error).to_string()));
            }
            Err(error) => return Err(error),
        }
        Ok(self.database.settle(sequence).await?)
    }

    async fn payload(&self, batch: i64) -> Result<Option<Bytes>, StoreError> {
        let stored = sqlx::query("SELECT payload FROM telemetry_batch WHERE sequence = ?").bind(batch).fetch_optional(&self.database.reader().await?).await?;
        Ok(stored.as_ref().map(content).transpose()?.map(Bytes::from))
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
