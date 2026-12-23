use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;

use crate::signals::{Batch, attributes, timestamp};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Batch {
    pub fn logs(&self) -> impl Iterator<Item = (&[KeyValue], &LogRecord)> {
        match self {
            Self::Logs(request) => request.resource_logs.as_slice(),
            Self::Metrics(_) | Self::Traces(_) => &[],
        }
        .iter()
        .flat_map(|group| group.scope_logs.iter().flat_map(|scope| &scope.log_records).map(move |record| (attributes(group.resource.as_ref()), record)))
    }
}

#[must_use]
pub fn record_time(log: &LogRecord, received: Timestamp) -> Timestamp { timestamp(log.time_unix_nano).or_else(|| timestamp(log.observed_time_unix_nano)).unwrap_or(received) }
