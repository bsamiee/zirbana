use core::ptr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use opentelemetry_proto::{tonic::common::v1::KeyValue, tonic::common::v1::any_value::Value};
use opentelemetry_semantic_conventions::attribute::{HTTP_ROUTE, SERVER_ADDRESS};
use serde::Serialize;
use sqlx::types::Json;
use sqlx_sqlite::SqliteConnection;

use super::{
    database::UnixNanos,
    errors::ErrorRow,
    latency::{HistogramRow, RequestRow},
};
use crate::signals::{self, record_time, text, timestamp};
use crate::{Batch, metrics::points};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct RecordRow<'batch> {
    pub(super) source: usize = 0,
    #[serde(skip)]
    attributes: &'batch [KeyValue],
    pub(super) first: UnixNanos,
    pub(super) last: UnixNanos,
    pub(super) traces: Vec<String> = Vec::new(),
    span: Option<String> = None,
    pub(super) severity: Option<i32> = None,
    pub(super) metric: Option<&'batch str> = None,
    #[serde(skip)]
    text: Option<Cow<'batch, str>> = None,
    request: Option<RequestRow<'batch>> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    histogram: Option<HistogramRow<'batch>> = None,
    errors: Vec<ErrorRow> = Vec::new(),
}

impl RecordRow<'_> {
    pub(super) fn matches_route(&self, route: &str) -> bool {
        let path = self.request.as_ref().and_then(|request| request.route).or_else(|| text(self.attributes, HTTP_ROUTE));
        let host = self.request.as_ref().and_then(|request| request.server).or_else(|| text(self.attributes, SERVER_ADDRESS));
        path == Some(route) || host.zip(path).is_some_and(|(host, path)| route.strip_prefix(host) == Some(path))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Batch {
    pub(super) fn rows(&self, received: Timestamp) -> Vec<RecordRow<'_>> {
        let measured = self.metrics().flat_map(|(attributes, metric)| {
            points(metric).enumerate().map(move |(index, point)| {
                let at = timestamp(point.time_unix_nano).unwrap_or(received).into();
                RecordRow {
                    attributes,
                    first: at,
                    last: at,
                    traces: point.exemplars.iter().filter_map(|sample| hex_identifier::<16>(&sample.trace_id)).collect(),
                    metric: Some(&metric.name),
                    histogram: HistogramRow::from_metric(metric, index),
                    ..
                }
            })
        });
        let logs = self.log_records().map(|(attributes, log)| {
            let at = record_time(log, received);
            let text = log.body.as_ref().and_then(|body| match body.value.as_ref()? {
                Value::StringValue(text) => Some(Cow::Borrowed(text.as_str())),
                _ => Some(Cow::Owned(signals::json(body).to_string())),
            });
            let errors = ErrorRow::from_log(log, text.as_deref(), at).into_iter().collect();
            RecordRow { attributes, first: at.into(), last: at.into(), traces: hex_identifier::<16>(&log.trace_id).into_iter().collect(), severity: Some(log.severity_number), text, errors, .. }
        });
        let spans = self.spans().map(|(attributes, span)| {
            let (start, end) = (timestamp(span.start_time_unix_nano), timestamp(span.end_time_unix_nano));
            let (start, end) = (start.or(end).unwrap_or(received), end.or(start).unwrap_or(received));
            RecordRow {
                attributes,
                first: start.min(end).into(),
                last: start.max(end).into(),
                traces: hex_identifier::<16>(&span.trace_id).into_iter().collect(),
                span: hex_identifier::<8>(&span.span_id),
                request: RequestRow::from_span(span),
                errors: ErrorRow::from_span(span, end),
                ..
            }
        });
        let sourced = measured.chain(logs).chain(spans).scan((0, None), |(source, earlier), row| {
            *source += usize::from(earlier.replace(row.attributes).is_some_and(|earlier| !ptr::eq(earlier, row.attributes)));
            Some(RecordRow { source: *source, ..row })
        });
        sourced.collect()
    }
}

pub(super) async fn index_batch(connection: &mut SqliteConnection, sequence: i64, rows: &[RecordRow<'_>]) -> sqlx::Result<()> {
    let sources = rows.chunk_by(|left, right| left.source == right.source).filter_map(|held| Some((labels(held.first()?.attributes), held.iter().filter_map(|row| row.severity).max())));
    let keys = rows.iter().flat_map(|row| row.traces.iter().cloned().chain(row.metric.map(hex::encode))).collect::<BTreeSet<_>>();
    let keys = keys.into_iter().collect::<Vec<_>>().join(" ");
    let bodies = rows.iter().enumerate().filter(|(_, row)| row.text.is_some()).map(|(position, row)| (position, row.text.as_deref(), None));
    let texts = bodies.chain([((1 << 28) - 1, None, Some(keys))]).collect::<Vec<_>>();
    let noted = rows.iter().enumerate().filter(|(_, row)| row.span.is_some() || row.request.is_some() || row.histogram.is_some() || !row.errors.is_empty()).collect::<Vec<_>>();
    let whole = sqlx::query(
        "
        INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value ->> 0 FROM json_each(?2);

        INSERT INTO telemetry_source (batch, position, resource, severity)
        SELECT ?1, key, resource.id, value ->> 1 FROM json_each(?2) CROSS JOIN telemetry_resource AS resource ON attributes = value ->> 0;

        INSERT INTO telemetry_text (rowid, body, keys) SELECT ?1 << 28 | value ->> 0, value ->> 1, value ->> 2 FROM json_each(?3);
        ",
    );
    whole.bind(sequence).bind(Json(sources.collect::<Vec<_>>())).bind(Json(texts)).execute(&mut *connection).await?;
    let each = sqlx::query(
        "
        INSERT INTO telemetry_record (id, resource, first, last, trace, span, severity, kind, route, server, method, failed, histogram)
        SELECT ?1 << 28 | value ->> 0, resource, value ->> '$[1].first', value ->> '$[1].last', unhex(value ->> '$[1].traces[0]'), unhex(value ->> '$[1].span'), value ->> '$[1].severity',
               value ->> '$[1].request.kind', value ->> '$[1].request.route', value ->> '$[1].request.server', value ->> '$[1].request.method', value ->> '$[1].request.failed',
               jsonb_extract(value, '$[1].histogram')
        FROM jsonb_each(?2) CROSS JOIN telemetry_source ON batch = ?1 AND position = value ->> '$[1].source';

        INSERT INTO telemetry_exception (identity, first, deployment)
        SELECT json_array(namespace, service, environment, json_remove(error.value -> 'exception', '$.message')) AS identity, min(error.value ->> 'at'), deployment
        FROM jsonb_each(?2) AS entry CROSS JOIN jsonb_each(entry.value, '$[1].errors') AS error
            CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | entry.value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource
        WHERE error.value ->> '$.exception.kind' IS NOT NULL GROUP BY identity
        ON CONFLICT (identity) DO UPDATE SET first = excluded.first, deployment = excluded.deployment WHERE excluded.first < first;

        INSERT INTO telemetry_error (record, at, name, message, exception)
        SELECT record.id, error.value ->> 'at', error.value ->> 'name', error.value ->> '$.exception.message',
               (SELECT id FROM telemetry_exception WHERE identity = json_array(namespace, service, environment, json_remove(error.value -> 'exception', '$.message')))
        FROM jsonb_each(?2) AS entry CROSS JOIN jsonb_each(entry.value, '$[1].errors') AS error
            CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | entry.value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource;
        ",
    );
    each.bind(sequence).bind(Json(noted)).execute(connection).await.map(drop)
}

pub(super) fn labels(attributes: &[KeyValue]) -> BTreeMap<String, serde_json::Value> { attributes.iter().map(|held| (held.key.clone(), held.value.as_ref().map_or_default(signals::json))).collect() }

pub(super) fn hex_identifier<const LENGTH: usize>(bytes: &[u8]) -> Option<String> { bytes.as_array::<LENGTH>().filter(|held| **held != [0; LENGTH]).map(hex::encode) }
