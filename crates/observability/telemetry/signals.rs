use core::{error::Error, iter, time::Duration};
use std::collections::BTreeSet;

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
use crate::metrics::metric_data_points;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attributes;
mod logs;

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

pub impl(crate) trait Record: Sized {
    type Group;

    fn of_resource(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, records: impl IntoIterator<Item = Self>) -> Self::Group;
}

macro_rules! batches {
    ($($signal:ident($request:ident { $groups:ident: $group:ident { $scopes:ident: $scope:ident { $records:ident: $record:ident } } }) by $retain:ident;)+) => {
        impl Batch {
            pub fn decode(signal: Signal, protocol: Protocol, bytes: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> {
                let batch = match signal { $(Signal::$signal => Self::$signal(protocol.decode(bytes)?),)+ };
                let unread = batch.metrics().find(|(_, metric)| protocol == Protocol::HttpJson && metric.data.is_none());
                unread.map_or(Ok(()), |(_, metric)| Err(format!("metric `{}` holds no data that can be read", metric.name)))?;
                Ok(batch)
            }

            pub const fn signal(&self) -> Signal { match self { $(Self::$signal(_) => Signal::$signal,)+ } }

            $(pub fn $records(&self) -> impl Iterator<Item = (&[KeyValue], &$record)> {
                let groups = if let Self::$signal(request) = self { request.$groups.as_slice() } else { &[] };
                groups.iter().flat_map(|group| {
                    let attributes = group.resource.as_ref().map_or_default(|resource| resource.attributes.as_slice());
                    group.$scopes.iter().flat_map(|scope| &scope.$records).map(move |record| (attributes, record))
                })
            })+

            pub fn encode(&self, protocol: Protocol) -> serde_json::Result<Vec<u8>> { match self { $(Self::$signal(request) => protocol.encode(request),)+ } }
            pub(crate) fn to_protobuf(&self) -> Vec<u8> { match self { $(Self::$signal(request) => request.encode_to_vec(),)+ } }

            pub fn with_records(mut self, positions: &BTreeSet<usize>) -> Self {
                let mut position = 0..;
                let mut keep = || position.next().is_some_and(|position| positions.contains(&position));
                match &mut self {
                    $(Self::$signal(request) => request.$groups.retain_mut(|group| {
                        group.$scopes.retain_mut(|scope| {
                            scope.$records.retain_mut(|record| $retain(record, &mut keep));
                            !scope.$records.is_empty()
                        });
                        !group.$scopes.is_empty()
                    }),)+
                }
                self
            }
        }

        $(impl FromIterator<$group> for Batch {
            fn from_iter<I: IntoIterator<Item = $group>>(resources: I) -> Self { Self::$signal($request { $groups: resources.into_iter().collect() }) }
        }

        impl Record for $record {
            type Group = $group;

            fn of_resource(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, records: impl IntoIterator<Item = Self>) -> $group {
                let resource = Resource { attributes: Attributes::from(attributes).0, ..Resource::default() };
                let scope = $scope { scope: Some(instrumentation_scope()), $records: records.into_iter().collect(), schema_url: SCHEMA_URL.to_owned() };
                $group { resource: Some(resource), $scopes: vec![scope], schema_url: SCHEMA_URL.to_owned() }
            }
        })+
    };
}

batches! {
    Metrics(ExportMetricsServiceRequest { resource_metrics: ResourceMetrics { scope_metrics: ScopeMetrics { metrics: Metric } } }) by retain_points;
    Logs(ExportLogsServiceRequest { resource_logs: ResourceLogs { scope_logs: ScopeLogs { log_records: LogRecord } } }) by retain_record;
    Traces(ExportTraceServiceRequest { resource_spans: ResourceSpans { scope_spans: ScopeSpans { spans: Span } } }) by retain_record;
}

impl Batch {
    pub fn new<R: Record>(attributes: impl IntoIterator<Item = opentelemetry::KeyValue>, records: impl IntoIterator<Item = R>) -> Self
    where Self: FromIterator<R::Group> {
        iter::once(R::of_resource(attributes, records)).collect()
    }

    pub fn record_count(&self) -> usize {
        let points = self.metrics().filter_map(|(_, metric)| metric.data.as_ref()).map(|data| metric_data_points!(series = data => series.data_points.len()));
        points.sum::<usize>() + self.log_records().count() + self.spans().count()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

pub(crate) fn instrumentation_scope() -> InstrumentationScope {
    InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() }
}

fn retain_record<R>(_: &mut R, keep: &mut dyn FnMut() -> bool) -> bool { keep() }

fn retain_points(metric: &mut Metric, keep: &mut dyn FnMut() -> bool) -> bool {
    metric.data.as_mut().is_some_and(|data| {
        metric_data_points!(series = data => {
            series.data_points.retain(|_| keep());
            !series.data_points.is_empty()
        })
    })
}

// --- [TIME]

pub fn unix_nanos(time: Timestamp) -> u64 { u64::try_from(time.as_nanosecond()).unwrap_or_default() }
pub fn timestamp(nanos: u64) -> Option<Timestamp> { (nanos != 0).then(|| Timestamp::from_nanosecond(nanos.into()).ok()).flatten() }

pub fn retry_delay(retry_after: &str, now: Timestamp) -> Option<Duration> {
    let text = retry_after.trim();
    text.parse().ok().map(Duration::from_secs).or_else(|| DateTimeParser::new().parse_timestamp(text).ok()?.duration_since(now).try_into().ok())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::attributes::{ServiceIdentity, resource_attributes, text};
pub use self::logs::{OutputStream, Severity, log_record, output_record};
