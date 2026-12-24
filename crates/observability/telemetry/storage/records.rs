use std::borrow::Cow;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::trace::v1::Span;
use serde::Serialize;

use super::database::UnixNanos;
use super::errors::ErrorRow;
use super::latency::RequestRow;
use crate::metrics::points;
use crate::signals::{Batch, json, metric_points, record_time, timestamp};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const INSERT: &str = "
    INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value FROM json_each(?2, '$.resources');

    WITH described AS MATERIALIZED (SELECT entry.key, resource.id FROM json_each(?2, '$.resources') AS entry CROSS JOIN telemetry_resource AS resource ON resource.attributes = entry.value)
    INSERT INTO telemetry_record (batch, position, resource, first, last, trace, span, severity, kind, route, method, failed, metric)
    SELECT ?1, value ->> 'position', described.id, value ->> 'first', value ->> 'last', value ->> 'trace', value ->> 'span', value ->> 'severity',
           value ->> '$.request.kind', value ->> '$.request.route', value ->> '$.request.method', value ->> '$.request.failed', value ->> 'metric'
    FROM json_each(?2, '$.records') AS entry CROSS JOIN described ON described.key = entry.value ->> 'resource';

    INSERT INTO telemetry_text (rowid, body)
    SELECT record.id, value ->> 'text'
    FROM json_each(?2, '$.records') CROSS JOIN telemetry_record AS record ON (record.batch, record.position) = (?1, value ->> 'position')
    WHERE value ->> 'text' IS NOT NULL;

    INSERT INTO telemetry_error (record, event, at, identity, message)
    SELECT record.id, error.value ->> 'event', error.value ->> 'at', iif(error.value ->> 'kind' IS NULL, NULL, json_array(
               namespace, service, environment, error.value ->> 'kind', error.value ->> 'function', error.value ->> 'file', error.value ->> 'frame'
           )), error.value ->> 'message'
    FROM json_each(?2, '$.records') AS entry CROSS JOIN json_each(entry.value, '$.errors') AS error
    CROSS JOIN telemetry_record AS record ON (record.batch, record.position) = (?1, entry.value ->> 'position') CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource;
";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Record {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>);

    fn retain(&mut self, held: &mut impl FnMut() -> bool) -> bool { held() }
}

impl Record for Metric {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>) {
        for point in points(self) {
            let at = timestamp(point.time_unix_nano).unwrap_or(rows.received);
            let traces = point.exemplars.iter().filter_map(|sample| trace_id(&sample.trace_id)).map(Some);
            let records = traces.chain([None]).map(|trace| RecordRow { trace, metric: Some(&self.name), ..rows.record([at; 2]) }).collect::<Vec<_>>();
            rows.records.extend(records);
            rows.position += 1;
        }
    }

    fn retain(&mut self, held: &mut impl FnMut() -> bool) -> bool {
        self.data.as_mut().is_some_and(|data| {
            metric_points!(data, series => {
                series.data_points.retain(|_| held());
                !series.data_points.is_empty()
            })
        })
    }
}

impl Record for LogRecord {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>) {
        let at = record_time(self, rows.received);
        let text = self.body.as_ref().and_then(|body| match body.value.as_ref()? {
            Value::StringValue(text) => Some(Cow::Borrowed(text.as_str())),
            _ => Some(Cow::Owned(json(body).to_string())),
        });
        let errors = ErrorRow::from_log(self, at).into_iter().collect();
        rows.records.push(RecordRow { trace: trace_id(&self.trace_id), severity: Some(self.severity_number), text, errors, ..rows.record([at; 2]) });
        rows.position += 1;
    }
}

impl Record for Span {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>) {
        let (start, end) = (timestamp(self.start_time_unix_nano), timestamp(self.end_time_unix_nano));
        let (start, end) = (start.or(end).unwrap_or(rows.received), end.or(start).unwrap_or(rows.received));
        let span = <[u8; 8]>::try_from(self.span_id.as_slice()).ok().map(SpanId::from_bytes).filter(|span| *span != SpanId::INVALID).map(|span| span.to_string());
        let (request, errors) = (RequestRow::from_span(self), ErrorRow::from_span(self, end));
        rows.records.push(RecordRow { trace: trace_id(&self.trace_id), span, request, errors, ..rows.record([start.min(end), start.max(end)]) });
        rows.position += 1;
    }
}

#[derive(Serialize)]
pub(crate) struct Rows<'batch> {
    #[serde(skip)]
    received: Timestamp,
    #[serde(skip)]
    position: u64,
    resources: Vec<BTreeMap<String, serde_json::Value>>,
    records: Vec<RecordRow<'batch>>,
}

#[derive(Serialize)]
struct RecordRow<'batch> {
    resource: usize,
    position: u64,
    first: UnixNanos,
    last: UnixNanos,
    trace: Option<String> = None,
    span: Option<String> = None,
    severity: Option<i32> = None,
    metric: Option<&'batch str> = None,
    text: Option<Cow<'batch, str>> = None,
    request: Option<RequestRow<'batch>> = None,
    errors: Vec<ErrorRow> = Vec::new(),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'batch> Rows<'batch> {
    pub(super) fn new(batch: &'batch Batch, received: Timestamp) -> Self {
        let mut rows = Self { received, position: 0, resources: Vec::new(), records: Vec::new() };
        batch.index(&mut rows);
        rows
    }

    fn record(&self, [first, last]: [Timestamp; 2]) -> RecordRow<'batch> { RecordRow { resource: self.resources.len(), position: self.position, first: first.into(), last: last.into(), .. } }

    pub(crate) fn describe(&mut self, attributes: &[KeyValue]) { self.resources.push(labels(attributes)); }
}

pub(super) fn labels(attributes: &[KeyValue]) -> BTreeMap<String, serde_json::Value> { attributes.iter().map(|held| (held.key.clone(), held.value.as_ref().map_or_default(json))).collect() }

fn trace_id(bytes: &[u8]) -> Option<String> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID).map(|trace| trace.to_string()) }
