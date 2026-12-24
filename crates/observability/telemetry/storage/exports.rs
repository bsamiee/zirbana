use std::collections::VecDeque;
use std::error::Report;

use serde::{Serialize, Serializer};

use super::{Queued, StoreError, TelemetryStore};
use crate::export::{Delivery, DeliveryError, OtlpExporter};
use crate::signals::Signal;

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn deliver(&self, exporter: &OtlpExporter, destination: &str) -> Result<Export, StoreError> {
        let mut export = Export::default();
        let mut owed = VecDeque::from(self.database.pending("telemetry", Some(destination)).await?);
        while let Some(Queued { sequence, item: (signal, batch), .. }) = owed.pop_front() {
            let Some(held) = self.payloads([batch]).await?.remove(&batch) else { continue };
            let refused = |records, reason| RefusedBatch { sequence: batch, signal, records, reason };
            match exporter.send(&held).await {
                Ok(Delivery::Accepted { warning }) => {
                    export.accepted += 1;
                    export.warnings.extend(warning);
                }
                Ok(Delivery::Rejected { records, reason }) => export.refused.push(refused(records, reason)),
                Err(error) if error.refuses_batch() => export.refused.push(refused(held.record_count() as u64, Report::new(error).to_string())),
                Err(error) => {
                    let waiting = owed.extract_if(.., |later| later.item.0 == signal);
                    export.pending += 1 + waiting.count() as u64;
                    export.failures.push(ExportFailure { signal, error });
                    continue;
                }
            }
            self.database.settle(sequence).await?;
        }
        Ok(export)
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
