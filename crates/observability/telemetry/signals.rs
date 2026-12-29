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
use opentelemetry_semantic_conventions::SCHEMA_URL;
use serde::{Deserialize, Serialize};

use crate::Protocol;
use crate::metrics::points;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attributes;
mod logs;
#[cfg(feature = "storage")]
pub(crate) mod stack_traces;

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

macro_rules! grouped {
    ($($request:ident { $groups:ident: { $scopes:ident: { $records:ident: $record:ident } } })+) => {$(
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
    )+};
}

grouped! {
    ExportMetricsServiceRequest { resource_metrics: { scope_metrics: { metrics: Metric } } }
    ExportLogsServiceRequest { resource_logs: { scope_logs: { log_records: LogRecord } } }
    ExportTraceServiceRequest { resource_spans: { scope_spans: { spans: Span } } }
}

impl FromIterator<ResourceMetrics> for Batch {
    fn from_iter<I: IntoIterator<Item = ResourceMetrics>>(resources: I) -> Self { Self::Metrics(ExportMetricsServiceRequest { resource_metrics: resources.into_iter().collect() }) }
}

impl FromIterator<ResourceLogs> for Batch {
    fn from_iter<I: IntoIterator<Item = ResourceLogs>>(resources: I) -> Self { Self::Logs(ExportLogsServiceRequest { resource_logs: resources.into_iter().collect() }) }
}

impl FromIterator<ResourceSpans> for Batch {
    fn from_iter<I: IntoIterator<Item = ResourceSpans>>(resources: I) -> Self { Self::Traces(ExportTraceServiceRequest { resource_spans: resources.into_iter().collect() }) }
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

    // --- [RECORDS]

    #[must_use]
    pub const fn signal(&self) -> Signal {
        match self {
            Self::Metrics(_) => Signal::Metrics,
            Self::Logs(_) => Signal::Logs,
            Self::Traces(_) => Signal::Traces,
        }
    }

    pub fn metrics(&self) -> impl Iterator<Item = (&[KeyValue], &Metric)> {
        let request = match self {
            Self::Metrics(request) => Some(request),
            Self::Logs(_) | Self::Traces(_) => None,
        };
        request.into_iter().flat_map(Grouped::records)
    }

    pub fn log_records(&self) -> impl Iterator<Item = (&[KeyValue], &LogRecord)> {
        let request = match self {
            Self::Logs(request) => Some(request),
            Self::Metrics(_) | Self::Traces(_) => None,
        };
        request.into_iter().flat_map(Grouped::records)
    }

    pub fn spans(&self) -> impl Iterator<Item = (&[KeyValue], &Span)> {
        let request = match self {
            Self::Traces(request) => Some(request),
            Self::Metrics(_) | Self::Logs(_) => None,
        };
        request.into_iter().flat_map(Grouped::records)
    }

    #[must_use]
    pub fn record_count(&self) -> usize { self.metrics().flat_map(|(_, metric)| points(metric)).count() + self.log_records().count() + self.spans().count() }

    #[must_use]
    pub fn is_empty(&self) -> bool { self.record_count() == 0 }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RESOURCES]

#[must_use]
pub fn resource_metrics(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, metrics: Vec<Metric>) -> ResourceMetrics {
    let scope = ScopeMetrics { scope: Some(instrumentation_scope()), metrics, schema_url: SCHEMA_URL.to_owned() };
    ResourceMetrics { resource: Some(resource(attributes)), scope_metrics: vec![scope], schema_url: SCHEMA_URL.to_owned() }
}

#[must_use]
pub fn resource_logs(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, log_records: Vec<LogRecord>) -> ResourceLogs {
    let scope = ScopeLogs { scope: Some(instrumentation_scope()), log_records, schema_url: SCHEMA_URL.to_owned() };
    ResourceLogs { resource: Some(resource(attributes)), scope_logs: vec![scope], schema_url: SCHEMA_URL.to_owned() }
}

#[must_use]
pub fn resource_spans(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, spans: Vec<Span>) -> ResourceSpans {
    let scope = ScopeSpans { scope: Some(instrumentation_scope()), spans, schema_url: SCHEMA_URL.to_owned() };
    ResourceSpans { resource: Some(resource(attributes)), scope_spans: vec![scope], schema_url: SCHEMA_URL.to_owned() }
}

fn resource(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>) -> Resource { Resource { attributes: Attributes::from(attributes).0, ..Resource::default() } }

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
