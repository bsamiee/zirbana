use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::Span;

use crate::otlp::Batch;

pub fn scope() -> InstrumentationScope { InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() } }

impl Batch {
    pub(crate) fn metric_data(&self) -> impl Iterator<Item = &Data> {
        match self {
            Self::Metrics(request) => request.resource_metrics.as_slice(),
            Self::Logs(_) | Self::Traces(_) => &[],
        }
        .iter()
        .flat_map(|group| &group.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .filter_map(|metric| metric.data.as_ref())
    }

    #[must_use]
    pub fn log_time(log: &LogRecord, received: Timestamp) -> Timestamp { timestamp(log.time_unix_nano).or_else(|| timestamp(log.observed_time_unix_nano)).unwrap_or(received) }

    #[must_use]
    pub fn attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a Value> {
        attributes.iter().find(|candidate| candidate.key == key)?.value.as_ref()?.value.as_ref()
    }

    pub fn logs(&self) -> impl Iterator<Item = (&[KeyValue], &LogRecord)> {
        match self {
            Self::Logs(request) => request.resource_logs.as_slice(),
            Self::Metrics(_) | Self::Traces(_) => &[],
        }
        .iter()
        .flat_map(|group| group.scope_logs.iter().flat_map(|scope| &scope.log_records).map(move |record| (attributes(group.resource.as_ref()), record)))
    }

    pub fn spans(&self) -> impl Iterator<Item = (&[KeyValue], &Span)> {
        match self {
            Self::Traces(request) => request.resource_spans.as_slice(),
            Self::Metrics(_) | Self::Logs(_) => &[],
        }
        .iter()
        .flat_map(|group| group.scope_spans.iter().flat_map(|scope| &scope.spans).map(move |span| (attributes(group.resource.as_ref()), span)))
    }
}

pub fn timestamp(nanos: u64) -> Option<Timestamp> { (nanos != 0).then(|| Timestamp::from_nanosecond(i128::from(nanos)).ok()).flatten() }

fn attributes(resource: Option<&Resource>) -> &[KeyValue] { resource.map_or(&[], |resource| &resource.attributes) }

pub fn string_attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a str> {
    match Batch::attribute(attributes, key)? {
        Value::StringValue(value) => Some(value),
        _ => None,
    }
}
