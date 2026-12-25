use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::trace::v1::Span;
use serde::Serialize;
use sqlx::types::Json;
use sqlx_sqlite::SqliteConnection;

use super::database::UnixNanos;
use super::errors::ErrorRow;
use super::latency::RequestRow;
use crate::metrics::points;
use crate::signals::{self, metric_points, record_time, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Record {
    fn rows(&self, received: Timestamp) -> impl Iterator<Item = RecordRow<'_>>;

    fn retain(&mut self, held: &mut impl FnMut() -> bool) -> bool { held() }
}

impl Record for Metric {
    fn rows(&self, received: Timestamp) -> impl Iterator<Item = RecordRow<'_>> {
        points(self).map(move |point| {
            let at = timestamp(point.time_unix_nano).unwrap_or(received).into();
            RecordRow { first: at, last: at, traces: point.exemplars.iter().filter_map(|sample| trace_id(&sample.trace_id)).collect(), metric: Some(&self.name), .. }
        })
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
    fn rows(&self, received: Timestamp) -> impl Iterator<Item = RecordRow<'_>> {
        let at = record_time(self, received);
        let text = self.body.as_ref().and_then(|body| match body.value.as_ref()? {
            Value::StringValue(text) => Some(Cow::Borrowed(text.as_str())),
            _ => Some(Cow::Owned(signals::json(body).to_string())),
        });
        let errors = ErrorRow::from_log(self, text.as_deref(), at).into_iter().collect();
        iter::once(RecordRow { first: at.into(), last: at.into(), traces: trace_id(&self.trace_id).into_iter().collect(), severity: Some(self.severity_number), text, errors, .. })
    }
}

impl Record for Span {
    fn rows(&self, received: Timestamp) -> impl Iterator<Item = RecordRow<'_>> {
        let (start, end) = (timestamp(self.start_time_unix_nano), timestamp(self.end_time_unix_nano));
        let (start, end) = (start.or(end).unwrap_or(received), end.or(start).unwrap_or(received));
        iter::once(RecordRow {
            first: start.min(end).into(),
            last: start.max(end).into(),
            traces: trace_id(&self.trace_id).into_iter().collect(),
            span: <[u8; 8]>::try_from(&*self.span_id).ok().map(SpanId::from_bytes).filter(|span| *span != SpanId::INVALID).map(|span| span.to_string()),
            request: RequestRow::from_span(self),
            errors: ErrorRow::from_span(self, end),
            ..
        })
    }
}

#[derive(Serialize)]
pub(crate) struct RecordRow<'batch> {
    pub(super) first: UnixNanos,
    pub(super) last: UnixNanos,
    pub(super) traces: Vec<String> = Vec::new(),
    span: Option<String> = None,
    pub(super) severity: Option<i32> = None,
    pub(super) metric: Option<&'batch str> = None,
    pub(super) text: Option<Cow<'batch, str>> = None,
    request: Option<RequestRow<'batch>> = None,
    errors: Vec<ErrorRow> = Vec::new(),
}

pub(super) type Rows<'batch> = [(&'batch [KeyValue], Vec<RecordRow<'batch>>)];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn placed<'rows, 'batch>(rows: &'rows Rows<'batch>) -> impl Iterator<Item = (usize, usize, &'rows RecordRow<'batch>)> {
    let sourced = rows.iter().enumerate().flat_map(|(source, (_, held))| held.iter().map(move |row| (source, row)));
    sourced.enumerate().map(|(position, (source, row))| (position, source, row))
}

pub(super) async fn index(connection: &mut SqliteConnection, sequence: i64, rows: &Rows<'_>) -> sqlx::Result<()> {
    let sources = rows.iter().map(|(attributes, held)| (labels(attributes), held.iter().filter_map(|row| row.severity).max())).collect::<Vec<_>>();
    let (noted, plain) = placed(rows).partition::<Vec<_>, _>(|(.., row)| row.request.is_some() || !row.errors.is_empty());
    let body = plain.iter().filter_map(|(.., row)| row.text.as_deref()).collect::<Vec<_>>().join("\n");
    let keys = placed(rows).flat_map(|(.., row)| row.traces.iter().cloned().chain(row.metric.map(hex::encode))).collect::<BTreeSet<_>>();
    let keys = keys.into_iter().collect::<Vec<_>>().join(" ");
    let whole = sqlx::query(
        "
        INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value ->> 0 FROM json_each(?2);

        INSERT INTO telemetry_source (batch, position, resource, severity)
        SELECT ?1, key, resource.id, value ->> 1 FROM json_each(?2) CROSS JOIN telemetry_resource AS resource ON attributes = value ->> 0;
        ",
    );
    whole.bind(sequence).bind(Json(sources)).execute(&mut *connection).await?;
    sqlx::query("INSERT INTO telemetry_text (rowid, body, keys) VALUES ((? + 1 << 28) - 1, ?, ?)").bind(sequence).bind(body).bind(keys).execute(&mut *connection).await?;
    if noted.is_empty() {
        return Ok(());
    }
    let each = sqlx::query(
        "
        INSERT INTO telemetry_record (id, resource, first, last, trace, span, severity, kind, route, method, failed)
        SELECT ?1 << 28 | value ->> 0, resource, value ->> '$[2].first', value ->> '$[2].last', unhex(value ->> '$[2].traces[0]'), unhex(value ->> '$[2].span'), value ->> '$[2].severity',
               value ->> '$[2].request.kind', value ->> '$[2].request.route', value ->> '$[2].request.method', value ->> '$[2].request.failed'
        FROM jsonb_each(?2) CROSS JOIN telemetry_source ON batch = ?1 AND position = value ->> 1;

        INSERT INTO telemetry_text (rowid, body) SELECT ?1 << 28 | value ->> 0, value ->> '$[2].text' FROM jsonb_each(?2) WHERE value ->> '$[2].text' IS NOT NULL;

        INSERT INTO telemetry_exception (identity, first, deployment)
        SELECT json_array(namespace, service, environment, json_remove(error.value -> 'exception', '$.message')) AS identity, min(error.value ->> 'at'), deployment
        FROM jsonb_each(?2) AS entry CROSS JOIN jsonb_each(entry.value, '$[2].errors') AS error
            CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | entry.value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource
        WHERE error.value ->> '$.exception.kind' IS NOT NULL GROUP BY identity
        ON CONFLICT (identity) DO UPDATE SET first = excluded.first, deployment = excluded.deployment WHERE excluded.first < first;

        INSERT INTO telemetry_error (record, event, at, name, message, exception)
        SELECT record.id, error.value ->> 'event', error.value ->> 'at', error.value ->> 'name', error.value ->> '$.exception.message',
               (SELECT id FROM telemetry_exception WHERE identity = json_array(namespace, service, environment, json_remove(error.value -> 'exception', '$.message')))
        FROM jsonb_each(?2) AS entry CROSS JOIN jsonb_each(entry.value, '$[2].errors') AS error
            CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | entry.value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource;
        ",
    );
    each.bind(sequence).bind(Json(noted)).execute(connection).await.map(drop)
}

pub(super) fn labels(attributes: &[KeyValue]) -> BTreeMap<String, serde_json::Value> { attributes.iter().map(|held| (held.key.clone(), held.value.as_ref().map_or_default(signals::json))).collect() }

pub(super) fn trace_id(bytes: &[u8]) -> Option<String> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID).map(|trace| trace.to_string()) }
