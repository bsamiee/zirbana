use core::{iter, ptr};
use std::{borrow::Cow, collections::BTreeMap};

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{HTTP_ROUTE, SERVER_ADDRESS};
use serde::Serialize;
use sqlx::types::Json;
use sqlx_sqlite::SqliteConnection;

use super::database::UnixNanos;
use super::queries::errors::{ErrorRow, exception_text};
use super::queries::requests::RequestRow;
use crate::Batch;
use crate::metrics::points;
use crate::signals::{text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct RecordRow<'batch> {
    pub(super) position: usize = 0,
    pub(super) source: usize = 0,
    #[serde(skip)]
    resource: &'batch [KeyValue],
    #[serde(skip)]
    pub(super) attributes: &'batch [KeyValue],
    pub(super) first: UnixNanos,
    pub(super) last: UnixNanos,
    pub(super) traces: Vec<String> = Vec::new(),
    span: Option<String> = None,
    pub(super) severity: Option<i32> = None,
    #[serde(skip)]
    pub(super) metric: Option<&'batch str> = None,
    #[serde(skip)]
    pub(super) event: Option<&'batch str> = None,
    #[serde(skip)]
    text: Option<Cow<'batch, str>> = None,
    route: Option<&'batch str> = None,
    server: Option<&'batch str> = None,
    #[serde(flatten)]
    request: Option<RequestRow<'batch>> = None,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<ErrorRow> = Vec::new(),
}

impl RecordRow<'_> {
    pub(super) fn matches_route(&self, address: &str) -> bool { self.route == Some(address) || self.server.zip(self.route).is_some_and(|(server, route)| address.strip_prefix(server) == Some(route)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Batch {
    pub(super) fn rows(&self, received: Timestamp) -> Vec<RecordRow<'_>> {
        let measured = self.metrics().flat_map(|(resource, metric)| {
            points(metric).map(move |point| {
                let at = timestamp(point.time_unix_nano).unwrap_or(received).into();
                let traces = point.exemplars.iter().filter_map(|sample| hex_identifier::<16>(&sample.trace_id)).collect();
                RecordRow { resource, attributes: point.attributes, first: at, last: at, traces, metric: Some(&metric.name), .. }
            })
        });
        let logs = self.log_records().map(|(resource, log)| {
            let (at, said) = (record_time(log, received), body(log));
            let errors = ErrorRow::from_log(resource, log, said.as_deref(), at).into_iter().collect();
            let mut thrown = exception_text(&log.attributes).peekable();
            let text = if thrown.peek().is_some() { Some(Cow::Owned(said.as_deref().into_iter().chain(thrown).join("\n"))) } else { said };
            let event = Some(log.event_name.as_str()).filter(|name| !name.is_empty());
            let traces = hex_identifier::<16>(&log.trace_id).into_iter().collect();
            RecordRow { resource, attributes: &log.attributes, first: at.into(), last: at.into(), traces, severity: Some(log.severity_number), event, text, errors, .. }
        });
        let spans = self.spans().map(|(resource, span)| {
            let ([start, end], message) = (span_extent(span, received), span.status.as_ref().map(|status| status.message.as_str()));
            let errors = ErrorRow::from_span(resource, span, end);
            let text = (!errors.is_empty()).then(|| iter::once(span.name.as_str()).chain(message).chain(span.events.iter().flat_map(|event| exception_text(&event.attributes))).join("\n").into());
            RecordRow {
                resource,
                attributes: &span.attributes,
                first: start.min(end).into(),
                last: start.max(end).into(),
                traces: hex_identifier::<16>(&span.trace_id).into_iter().collect(),
                span: hex_identifier::<8>(&span.span_id),
                text,
                request: RequestRow::from_span(span),
                errors,
                ..
            }
        });
        let placed = measured.chain(logs).chain(spans).enumerate().scan((0, None), |(source, earlier), (position, row)| {
            *source += usize::from(earlier.replace(row.resource).is_some_and(|earlier| !ptr::eq(earlier, row.resource)));
            let stated = |key| text(row.attributes, key).or_else(|| text(row.resource, key));
            let route = row.request.as_ref().and_then(|request| request.route).or_else(|| stated(HTTP_ROUTE));
            Some(RecordRow { position, source: *source, route, server: stated(SERVER_ADDRESS), ..row })
        });
        placed.collect()
    }
}

pub(super) fn labels(attributes: &[KeyValue]) -> BTreeMap<String, serde_json::Value> {
    attributes.iter().map(|attribute| (attribute.key.clone(), attribute.value.as_ref().map_or_default(json))).collect()
}

pub(super) fn json(value: &AnyValue) -> serde_json::Value {
    match &value.value {
        None | Some(Value::StringValueStrindex(_)) => serde_json::Value::Null,
        Some(Value::StringValue(text)) => text.as_str().into(),
        Some(Value::BoolValue(flag)) => (*flag).into(),
        Some(Value::IntValue(number)) => (*number).into(),
        Some(Value::DoubleValue(number)) => (*number).into(),
        Some(Value::ArrayValue(array)) => array.values.iter().map(json).collect(),
        Some(Value::KvlistValue(list)) => list.values.iter().map(|entry| (entry.key.clone(), entry.value.as_ref().map_or_default(json))).collect(),
        Some(Value::BytesValue(bytes)) => hex::encode(bytes).into(),
    }
}

pub(super) fn record_time(log: &LogRecord, received: Timestamp) -> Timestamp { timestamp(log.time_unix_nano).or_else(|| timestamp(log.observed_time_unix_nano)).unwrap_or(received) }

pub(super) fn span_extent(span: &Span, received: Timestamp) -> [Timestamp; 2] {
    let (start, end) = (timestamp(span.start_time_unix_nano), timestamp(span.end_time_unix_nano));
    [start.or(end).unwrap_or(received), end.or(start).unwrap_or(received)]
}

pub(super) fn body(log: &LogRecord) -> Option<Cow<'_, str>> { value_text(log.body.as_ref()?) }
pub(super) fn attribute_text(attribute: &KeyValue) -> Option<Cow<'_, str>> { value_text(attribute.value.as_ref()?) }

pub(super) fn name_key(name: &str) -> String { hex::encode(name) }
pub(super) fn attribute_key(name: &str, value: &str) -> Option<String> { (name.len() + value.len() <= 128).then(|| hex::encode(format!("{name}={value}"))) }
pub(super) fn hex_identifier<const LENGTH: usize>(bytes: &[u8]) -> Option<String> { bytes.as_array::<LENGTH>().filter(|identifier| **identifier != [0; LENGTH]).map(hex::encode) }

pub(super) async fn index_batch(connection: &mut SqliteConnection, sequence: i64, rows: &[RecordRow<'_>]) -> sqlx::Result<()> {
    let sources = rows.chunk_by(|left, right| left.source == right.source);
    let stated = |resource| labels(resource).into_iter().filter(|(_, value)| *value != "").collect::<BTreeMap<_, _>>();
    let sources = sources.filter_map(|rows| Some((stated(rows.first()?.resource), rows.iter().filter_map(|row| row.severity).max()))).collect::<Vec<_>>();
    let event_keys = |row: &RecordRow<'_>| {
        let attributes = row.attributes.iter().filter(|_| row.event.is_some()).filter_map(|attribute| attribute_key(&attribute.key, &attribute_text(attribute)?));
        row.event.map(name_key).into_iter().chain(attributes).collect::<Vec<_>>()
    };
    let keys = rows.iter().flat_map(|row| row.traces.iter().cloned().chain(row.metric.map(name_key)).chain(event_keys(row))).sorted_unstable().dedup().join(" ");
    let texts = rows.iter().filter_map(|row| Some((row.position, Some(row.text.as_deref()?), None))).chain([((1 << 28) - 1, None, Some(keys))]).collect::<Vec<_>>();
    let is_indexed = |row: &RecordRow<'_>| row.metric.is_none() && !row.traces.is_empty() || row.span.is_some() || row.request.is_some() || !row.errors.is_empty();
    let records = rows.iter().filter(|row| is_indexed(row)).collect::<Vec<_>>();
    sqlx::query(include_str!("records.sql")).bind(Json((sources, texts, records))).bind(sequence).execute(connection).await.map(drop)
}

fn value_text(value: &AnyValue) -> Option<Cow<'_, str>> {
    Some(match value.value.as_ref()? {
        Value::StringValue(text) => Cow::Borrowed(text),
        _ => Cow::Owned(json(value).to_string()),
    })
}
