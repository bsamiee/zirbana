use std::collections::HashSet;

use jiff::Timestamp;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::SCHEMA_URL;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::Serialize;

use crate::otlp::Batch;

#[must_use]
pub fn scope() -> InstrumentationScope { InstrumentationScope { name: env!("CARGO_PKG_NAME").to_owned(), version: env!("CARGO_PKG_VERSION").to_owned(), ..InstrumentationScope::default() } }

#[must_use]
pub fn resource_metrics(resource: Resource, metrics: Vec<Metric>) -> ResourceMetrics {
    ResourceMetrics { resource: Some(resource), schema_url: SCHEMA_URL.to_owned(), scope_metrics: vec![ScopeMetrics { scope: Some(scope()), schema_url: SCHEMA_URL.to_owned(), metrics }] }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Service {
    pub namespace: Option<String>,
    #[serde(rename = "service")]
    pub name: Option<String>,
    pub environment: Option<String>,
}

impl Service {
    pub(super) fn read(resource: &[KeyValue]) -> Self {
        let read = |key| string_attribute(resource, key).map(str::to_owned);
        Self { namespace: read(SERVICE_NAMESPACE), name: read(SERVICE_NAME), environment: read(DEPLOYMENT_ENVIRONMENT_NAME) }
    }
}

pub(super) fn trace_id(bytes: &[u8]) -> Option<TraceId> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID) }

pub(super) fn first_span(seen: &mut HashSet<(TraceId, SpanId)>, span: &Span) -> bool {
    let id = span.span_id.as_slice().try_into().ok().map(SpanId::from_bytes).filter(|id| *id != SpanId::INVALID);
    trace_id(&span.trace_id).zip(id).is_none_or(|identity| seen.insert(identity))
}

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
    pub fn attribute<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes Value> {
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

#[must_use]
pub fn timestamp(nanos: u64) -> Option<Timestamp> { (nanos != 0).then(|| Timestamp::from_nanosecond(i128::from(nanos)).ok()).flatten() }

fn attributes(resource: Option<&Resource>) -> &[KeyValue] { resource.map_or(&[], |resource| &resource.attributes) }

#[must_use]
pub fn string_attribute<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes str> {
    match Batch::attribute(attributes, key)? {
        Value::StringValue(value) => Some(value),
        _ => None,
    }
}

pub(crate) fn decode_json<'text, T: serde::Deserialize<'text>>(text: &'text [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(text);
    serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)))
}
