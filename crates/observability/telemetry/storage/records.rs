use core::iter;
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

pub(super) const RECORDS: &str = "
    INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value FROM json_each(?3);

    WITH described AS MATERIALIZED (SELECT key, resource.id FROM json_each(?3) CROSS JOIN telemetry_resource AS resource ON attributes = value)
    INSERT INTO telemetry_record (id, position, count, resource, first, last, trace, span, severity, kind, route, method, failed, metric)
    SELECT ?1 << 28 | entry.key, value ->> 'position', value ->> 'count', described.id, value ->> 'first', value ->> 'last', unhex(value ->> 'trace'), unhex(value ->> 'span'),
           value ->> 'severity', value ->> '$.request.kind', value ->> '$.request.route', value ->> '$.request.method', value ->> '$.request.failed', value ->> 'metric'
    FROM jsonb_each(?2) AS entry CROSS JOIN described ON described.key = value ->> 'resource';

    INSERT INTO telemetry_text (rowid, body) SELECT ?1 << 28 | key, value ->> 'text' FROM jsonb_each(?2) WHERE value ->> 'text' IS NOT NULL;
";

pub(super) const ERRORS: &str = "
    INSERT INTO telemetry_exception (identity, first, deployment)
    SELECT json_array(namespace, service, environment, json_remove(value -> '$[1].exception', '$.message')) AS identity, min(value ->> '$[1].at'), deployment
    FROM json_each(?2) CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource
    WHERE value ->> '$[1].exception.kind' IS NOT NULL GROUP BY identity
    ON CONFLICT (identity) DO UPDATE SET first = excluded.first, deployment = excluded.deployment WHERE excluded.first < first;

    INSERT INTO telemetry_error (record, event, at, message, exception)
    SELECT record.id, value ->> '$[1].event', value ->> '$[1].at', value ->> '$[1].exception.message',
           (SELECT id FROM telemetry_exception WHERE identity = json_array(namespace, service, environment, json_remove(value -> '$[1].exception', '$.message')))
    FROM json_each(?2) CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource;
";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Record {
    fn rows(&self, received: Timestamp) -> Vec<Vec<RecordRow<'_>>>;

    fn retain(&mut self, held: &mut impl FnMut() -> bool) -> bool { held() }
}

impl Record for Metric {
    fn rows(&self, received: Timestamp) -> Vec<Vec<RecordRow<'_>>> {
        let points = points(self).collect::<Vec<_>>();
        let runs = points.chunk_by(|left, right| left.time_unix_nano == right.time_unix_nano).map(|run| {
            let at = run.first().and_then(|point| timestamp(point.time_unix_nano)).unwrap_or(received).into();
            let row = |position, count, trace| RecordRow { position, count, first: at, last: at, trace, metric: Some(&self.name), .. };
            let traced = run.iter().enumerate().flat_map(|(position, point)| point.exemplars.iter().filter_map(|sample| trace_id(&sample.trace_id)).map(move |trace| (position, trace)));
            iter::once(row(0, run.len(), None)).chain(traced.map(|(position, trace)| row(position, 1, Some(trace)))).collect()
        });
        runs.collect()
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
    fn rows(&self, received: Timestamp) -> Vec<Vec<RecordRow<'_>>> {
        let at = record_time(self, received);
        let text = self.body.as_ref().and_then(|body| match body.value.as_ref()? {
            Value::StringValue(text) => Some(Cow::Borrowed(text.as_str())),
            _ => Some(Cow::Owned(json(body).to_string())),
        });
        let errors = ErrorRow::from_log(self, at).into_iter().collect();
        vec![vec![RecordRow { first: at.into(), last: at.into(), trace: trace_id(&self.trace_id), severity: Some(self.severity_number), text, errors, .. }]]
    }
}

impl Record for Span {
    fn rows(&self, received: Timestamp) -> Vec<Vec<RecordRow<'_>>> {
        let (start, end) = (timestamp(self.start_time_unix_nano), timestamp(self.end_time_unix_nano));
        let (start, end) = (start.or(end).unwrap_or(received), end.or(start).unwrap_or(received));
        let span = <[u8; 8]>::try_from(self.span_id.as_slice()).ok().map(SpanId::from_bytes).filter(|span| *span != SpanId::INVALID).map(|span| span.to_string());
        let (request, errors) = (RequestRow::from_span(self), ErrorRow::from_span(self, end));
        vec![vec![RecordRow { first: start.min(end).into(), last: start.max(end).into(), trace: trace_id(&self.trace_id), span, request, errors, .. }]]
    }
}

pub(super) struct Rows<'batch> {
    pub(super) resources: Vec<BTreeMap<String, serde_json::Value>>,
    pub(super) records: Vec<RecordRow<'batch>>,
}

#[derive(Serialize)]
pub(crate) struct RecordRow<'batch> {
    resource: usize = 0,
    position: usize = 0,
    count: usize = 1,
    first: UnixNanos,
    last: UnixNanos,
    trace: Option<String> = None,
    span: Option<String> = None,
    severity: Option<i32> = None,
    metric: Option<&'batch str> = None,
    text: Option<Cow<'batch, str>> = None,
    request: Option<RequestRow<'batch>> = None,
    #[serde(skip)]
    errors: Vec<ErrorRow> = Vec::new(),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'batch> Rows<'batch> {
    pub(super) fn new(batch: &'batch Batch, received: Timestamp) -> Self {
        let (resources, groups): (Vec<_>, Vec<_>) = batch.rows(received).into_iter().map(|(attributes, runs)| (labels(attributes), runs)).unzip();
        let runs = groups.into_iter().enumerate().flat_map(|(resource, runs)| runs.into_iter().map(move |rows| (resource, rows)));
        let records = runs.scan(0, |next, (resource, rows)| {
            let start = *next;
            *next += rows.first().map_or(0, |row| row.count);
            Some(rows.into_iter().map(move |row| RecordRow { resource, position: start + row.position, ..row }))
        });
        Self { resources, records: records.flatten().collect() }
    }

    pub(super) fn errors(&self) -> Vec<(usize, &ErrorRow)> { self.records.iter().enumerate().flat_map(|(ordinal, row)| row.errors.iter().map(move |error| (ordinal, error))).collect() }

    pub(super) fn period(&self) -> [Option<UnixNanos>; 2] { [self.records.iter().map(|row| row.first).min(), self.records.iter().map(|row| row.last).max()] }
}

pub(super) fn labels(attributes: &[KeyValue]) -> BTreeMap<String, serde_json::Value> { attributes.iter().map(|held| (held.key.clone(), held.value.as_ref().map_or_default(json))).collect() }

fn trace_id(bytes: &[u8]) -> Option<String> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID).map(|trace| trace.to_string()) }
