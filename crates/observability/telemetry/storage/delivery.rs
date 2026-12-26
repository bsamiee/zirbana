use std::{collections::BTreeMap, error::Report};

use futures::future::join_all;
use jiff::Timestamp;
use prost::bytes::Bytes;
use serde::{Serialize, Serializer};

use super::{Queued, StoreError, TelemetryStore, content};
use crate::Protocol;
use crate::export::{Delivery, DeliveryError, Disposition, OtlpExporter};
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
        let pending = self.database.pending::<(Signal, i64)>("telemetry", Some(destination)).await?;
        let mut by_signal = BTreeMap::<_, Vec<_>>::new();
        pending.into_iter().for_each(|queued| by_signal.entry(queued.item.0).or_default().push(queued));
        let signals = by_signal.into_iter().map(|(signal, batches)| self.deliver_signal(exporter, signal, batches, now));
        Ok(join_all(signals).await.into_iter().fold(Export::default(), Export::and))
    }

    async fn deliver_signal(&self, exporter: &OtlpExporter, signal: Signal, batches: Vec<Queued<(Signal, i64)>>, now: Timestamp) -> Export {
        let mut export = Export { pending: batches.len() as u64, ..Export::default() };
        let delivering = async {
            for Queued { sequence, item: (_, batch), .. } in batches {
                let stored = sqlx::query("SELECT payload FROM telemetry_batch WHERE sequence = ?").bind(batch).fetch_optional(&self.database.reader().await?).await;
                if let Some(payload) = stored.and_then(|row| row.as_ref().map(content).transpose()).map_err(StoreError::from)?.map(Bytes::from) {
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
                }
                self.database.settle(sequence).await?;
                export.pending -= 1;
            }
            Ok(())
        };
        let ended = [delivering.await, self.expire(now).await.map_err(DeliveryError::from)];
        export.failures.extend(ended.into_iter().filter_map(Result::err).map(|error| ExportFailure { signal, error }));
        export
    }
}

fn error_text<S: Serializer>(error: &DeliveryError, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
