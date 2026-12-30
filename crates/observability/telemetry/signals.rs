use core::{error::Error, time::Duration};

use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use opentelemetry_proto::transform::common::tonic::Attributes;
use prost::Message;
use serde::{Deserialize, Serialize};

use crate::Protocol;
use crate::metrics::points;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attributes;
mod logs;
#[cfg(feature = "storage")]
pub(crate) mod stack_traces;

// --- [VALUES] --------------------------------------------------------------------------

const SCHEMA_URL: &str = "https://opentelemetry.io/schemas/1.46.0";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::IntoStaticStr, strum::Display, strum::EnumString, strum::VariantArray)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "TelemetrySignal"))]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Signal {
    Metrics,
    Logs,
    Traces,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "signal", content = "data", rename_all = "snake_case")]
pub enum Batch {
    Metrics(#[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))] ExportMetricsServiceRequest),
    Logs(#[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))] ExportLogsServiceRequest),
    Traces(#[cfg_attr(feature = "schema", schemars(with = "serde_json::Value"))] ExportTraceServiceRequest),
}

pub(crate) trait Grouped {
    type Record;

    fn records(&self) -> impl Iterator<Item = (&[KeyValue], &Self::Record)>;

    #[cfg(feature = "storage")]
    fn retain(&mut self, keep: &mut dyn FnMut(&mut Self::Record) -> bool);
}

macro_rules! batches {
    ($($signal:ident($request:ident { $groups:ident: $group:ident { $scopes:ident: $scope:ident { $records:ident: $record:ident } } }))+) => {$(
        impl Grouped for $request {
            type Record = $record;

            fn records(&self) -> impl Iterator<Item = (&[KeyValue], &$record)> {
                self.$groups.iter().flat_map(|group| {
                    let attributes = group.resource.as_ref().map_or_default(|resource| resource.attributes.as_slice());
                    group.$scopes.iter().flat_map(|scope| &scope.$records).map(move |record| (attributes, record))
                })
            }

            #[cfg(feature = "storage")]
            fn retain(&mut self, keep: &mut dyn FnMut(&mut $record) -> bool) {
                self.$groups.retain_mut(|group| {
                    group.$scopes.retain_mut(|scope| {
                        scope.$records.retain_mut(&mut *keep);
                        !scope.$records.is_empty()
                    });
                    !group.$scopes.is_empty()
                });
            }
        }

        impl FromIterator<$group> for Batch {
            fn from_iter<I: IntoIterator<Item = $group>>(resources: I) -> Self { Self::$signal($request { $groups: resources.into_iter().collect() }) }
        }

        impl Batch {
            pub fn $records(&self) -> impl Iterator<Item = (&[KeyValue], &$record)> {
                let request = if let Self::$signal(request) = self { Some(request) } else { None };
                request.into_iter().flat_map(Grouped::records)
            }
        }

        #[must_use]
        pub fn $groups(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, $records: Vec<$record>) -> $group {
            let resource = Resource { attributes: Attributes::from(attributes).0, ..Resource::default() };
            let scope = $scope { scope: Some(instrumentation_scope()), $records, schema_url: SCHEMA_URL.to_owned() };
            $group { resource: Some(resource), $scopes: vec![scope], schema_url: SCHEMA_URL.to_owned() }
        }
    )+};
}

batches! {
    Metrics(ExportMetricsServiceRequest { resource_metrics: ResourceMetrics { scope_metrics: ScopeMetrics { metrics: Metric } } })
    Logs(ExportLogsServiceRequest { resource_logs: ResourceLogs { scope_logs: ScopeLogs { log_records: LogRecord } } })
    Traces(ExportTraceServiceRequest { resource_spans: ResourceSpans { scope_spans: ScopeSpans { spans: Span } } })
}

impl Batch {
    // --- [ENCODING]

    pub fn decode(signal: Signal, protocol: Protocol, bytes: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let batch = match signal {
            Signal::Metrics => Self::Metrics(protocol.decode(bytes)?),
            Signal::Logs => Self::Logs(protocol.decode(bytes)?),
            Signal::Traces => Self::Traces(protocol.decode(bytes)?),
        };
        let unread = batch.metrics().find(|(_, metric)| protocol == Protocol::HttpJson && metric.data.is_none());
        unread.map_or(Ok(()), |(_, metric)| Err(format!("metric `{}` holds no data that can be read", metric.name)))?;
        Ok(batch)
    }

    pub fn encode(&self, protocol: Protocol) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::Metrics(request) => protocol.encode(request),
            Self::Logs(request) => protocol.encode(request),
            Self::Traces(request) => protocol.encode(request),
        }
    }

    #[must_use]
    pub fn to_protobuf(&self) -> Vec<u8> {
        match self {
            Self::Metrics(request) => request.encode_to_vec(),
            Self::Logs(request) => request.encode_to_vec(),
            Self::Traces(request) => request.encode_to_vec(),
        }
    }

    // --- [RECORDS]

    #[must_use]
    pub const fn signal(&self) -> Signal {
        match self {
            Self::Metrics(_) => Signal::Metrics,
            Self::Logs(_) => Signal::Logs,
            Self::Traces(_) => Signal::Traces,
        }
    }

    #[must_use]
    pub fn record_count(&self) -> usize { self.metrics().flat_map(|(_, metric)| points(metric)).count() + self.log_records().count() + self.spans().count() }

    #[must_use]
    pub fn is_empty(&self) -> bool { self.record_count() == 0 }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn instrumentation_scope() -> InstrumentationScope {
    InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() }
}

// --- [TIME]

#[must_use]
pub fn unix_nanos(time: Timestamp) -> u64 { u64::try_from(time.as_nanosecond()).unwrap_or_default() }

#[must_use]
pub fn timestamp(nanos: u64) -> Option<Timestamp> { (nanos != 0).then(|| Timestamp::from_nanosecond(nanos.into()).ok()).flatten() }

#[must_use]
pub fn retry_delay(retry_after: &str, now: Timestamp) -> Option<Duration> {
    let text = retry_after.trim();
    text.parse().ok().map(Duration::from_secs).or_else(|| DateTimeParser::new().parse_timestamp(text).ok()?.duration_since(now).try_into().ok())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::attributes::{ServiceIdentity, resource_attributes, text};
pub use self::logs::{OutputStream, Severity, log_record, output_record};
#[cfg(feature = "storage")]
pub(crate) use self::logs::{append, with_severity};
