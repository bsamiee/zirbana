use std::borrow::Cow;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::trace::v1::Span;
use serde::Serialize;

use super::database::UnixNanos;
use super::exceptions::ErrorRow;
use super::latency::RequestRow;
use crate::metrics::{Instrument, Point, Reading, points};
use crate::signals::{Batch, json, metric_points, record_time, timestamp};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const INSERT: &str = "
    INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value FROM json_each(?2, '$.resources');

    WITH described AS MATERIALIZED (SELECT entry.key, resource.id FROM json_each(?2, '$.resources') AS entry CROSS JOIN telemetry_resource AS resource ON resource.attributes = entry.value)
    INSERT INTO telemetry_record (batch, position, resource, first, last, trace, severity)
    SELECT ?1, value ->> 'position', described.id, value ->> 'first', value ->> 'last', value ->> 'trace', value ->> 'severity'
    FROM json_each(?2, '$.records') AS entry CROSS JOIN described ON described.key = entry.value ->> 'resource';

    INSERT INTO telemetry_text (rowid, body)
    SELECT record.id, entry.value ->> 'text'
    FROM json_each(?2, '$.records') AS entry CROSS JOIN telemetry_record AS record ON (record.batch, record.position) = (?1, entry.value ->> 'position')
    WHERE entry.value ->> 'text' IS NOT NULL;

    INSERT INTO telemetry_request (record, span, ended, kind, route, method, duration, failed)
    SELECT record.id, value ->> 'span', value ->> 'ended', value ->> 'kind', value ->> 'route', value ->> 'method', value ->> 'duration', value ->> 'failed'
    FROM json_each(?2, '$.requests') AS entry CROSS JOIN telemetry_record AS record ON (record.batch, record.position) = (?1, entry.value ->> 'position');

    INSERT INTO telemetry_error (record, event, span, at, kind, function, file, frame, message)
    SELECT record.id, value ->> 'event', value ->> 'span', value ->> 'at', value ->> 'kind', value ->> 'function', value ->> 'file', value ->> 'frame', value ->> 'message'
    FROM json_each(?2, '$.errors') AS entry CROSS JOIN telemetry_record AS record ON (record.batch, record.position) = (?1, entry.value ->> 'position');

    WITH described AS MATERIALIZED (SELECT entry.key, resource.id FROM json_each(?2, '$.resources') AS entry CROSS JOIN telemetry_resource AS resource ON resource.attributes = entry.value)
    INSERT OR IGNORE INTO telemetry_series (resource, name, unit, instrument, attributes)
    SELECT described.id, value ->> 'name', value ->> 'unit', value ->> 'instrument', value -> 'attributes'
    FROM json_each(?2, '$.points') AS entry CROSS JOIN described ON described.key = entry.value ->> 'resource';

    WITH described AS MATERIALIZED (SELECT entry.key, resource.id FROM json_each(?2, '$.resources') AS entry CROSS JOIN telemetry_resource AS resource ON resource.attributes = entry.value)
    INSERT INTO telemetry_point (series, at, batch, position, value)
    SELECT series.id, entry.value ->> 'at', ?1, entry.value ->> 'position', entry.value ->> 'value'
    FROM json_each(?2, '$.points') AS entry CROSS JOIN described ON described.key = entry.value ->> 'resource'
    CROSS JOIN telemetry_series AS series ON (series.resource, series.name, series.attributes, series.unit, series.instrument)
        = (described.id, entry.value ->> 'name', entry.value -> 'attributes', entry.value ->> 'unit', entry.value ->> 'instrument');
";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Record {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>);

    fn retain(&mut self, held: &mut impl FnMut() -> bool) -> bool { held() }
}

impl Record for Metric {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>) {
        for Point { time_unix_nano, attributes, exemplars, readings } in points(self) {
            let at = timestamp(time_unix_nano).unwrap_or(rows.received);
            let traces = exemplars.iter().filter_map(|sample| trace_id(&sample.trace_id)).map(Some);
            rows.records.extend(traces.chain([None]).map(|trace| RecordRow { trace, ..RecordRow::new(rows.position, rows.resources.len(), [at; 2]) }));
            rows.points.extend(readings.into_iter().map(|Reading { name, unit, instrument, quantile, value }| PointRow {
                resource: rows.resources.len(),
                position: rows.position,
                name,
                unit,
                instrument,
                attributes: labels(attributes).chain(quantile.map(|quantile| ("quantile", quantile.into()))).collect(),
                at: at.into(),
                value,
            }));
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
        let body = self.body.as_ref().and_then(|body| match body.value.as_ref()? {
            Value::StringValue(text) => Some(Cow::Borrowed(text.as_str())),
            _ => Some(Cow::Owned(json(body).to_string())),
        });
        rows.errors.extend(ErrorRow::from_log(self, rows.position, at));
        rows.records.push(RecordRow { trace: trace_id(&self.trace_id), severity: Some(self.severity_number), text: body, ..RecordRow::new(rows.position, rows.resources.len(), [at; 2]) });
        rows.position += 1;
    }
}

impl Record for Span {
    fn index<'batch>(&'batch self, rows: &mut Rows<'batch>) {
        let (start, end) = (timestamp(self.start_time_unix_nano), timestamp(self.end_time_unix_nano));
        let (start, end) = (start.or(end).unwrap_or(rows.received), end.or(start).unwrap_or(rows.received));
        rows.requests.extend(RequestRow::from_span(self, rows.position));
        rows.errors.extend(ErrorRow::from_span(self, rows.position, end));
        rows.records.push(RecordRow { trace: trace_id(&self.trace_id), ..RecordRow::new(rows.position, rows.resources.len(), [start.min(end), start.max(end)]) });
        rows.position += 1;
    }
}

#[derive(Serialize)]
pub(crate) struct Rows<'batch> {
    #[serde(skip)]
    received: Timestamp,
    #[serde(skip)]
    position: u64,
    resources: Vec<BTreeMap<&'batch str, serde_json::Value>>,
    records: Vec<RecordRow<'batch>>,
    requests: Vec<RequestRow<'batch>>,
    errors: Vec<ErrorRow>,
    points: Vec<PointRow<'batch>>,
}

#[derive(Serialize)]
struct RecordRow<'batch> {
    resource: usize,
    position: u64,
    first: UnixNanos,
    last: UnixNanos,
    trace: Option<String>,
    severity: Option<i32>,
    text: Option<Cow<'batch, str>>,
}

#[derive(Serialize)]
struct PointRow<'batch> {
    resource: usize,
    position: u64,
    name: Cow<'batch, str>,
    unit: &'batch str,
    instrument: Instrument,
    attributes: BTreeMap<&'batch str, serde_json::Value>,
    at: UnixNanos,
    value: Option<f64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'batch> Rows<'batch> {
    pub(super) fn new(batch: &'batch Batch, received: Timestamp) -> Self {
        let mut rows = Self { received, position: 0, resources: Vec::new(), records: Vec::new(), requests: Vec::new(), errors: Vec::new(), points: Vec::new() };
        batch.index(&mut rows);
        rows
    }

    pub(crate) fn describe(&mut self, attributes: &'batch [KeyValue]) { self.resources.push(labels(attributes).collect()); }

    pub(super) fn range(&self) -> Option<[UnixNanos; 2]> { Some([self.records.iter().map(|record| record.first).min()?, self.records.iter().map(|record| record.last).max()?]) }
}

impl RecordRow<'_> {
    fn new(position: u64, resources: usize, [first, last]: [Timestamp; 2]) -> Self {
        Self { resource: resources, position, first: first.into(), last: last.into(), trace: None, severity: None, text: None }
    }
}

fn labels(attributes: &[KeyValue]) -> impl Iterator<Item = (&str, serde_json::Value)> { attributes.iter().map(|held| (held.key.as_str(), held.value.as_ref().map_or_default(json))) }

pub(super) fn trace_id(bytes: &[u8]) -> Option<String> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID).map(|trace| trace.to_string()) }
