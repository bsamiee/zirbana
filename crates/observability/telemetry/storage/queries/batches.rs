use core::{fmt, future::ready};
use std::collections::BTreeSet;

use futures::{Stream, StreamExt, TryStreamExt};
use jiff::{Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use sqlx::{Row, types::Json};
use sqlx_sqlite::SqliteRow;
use uuid::Uuid;

use super::errors::is_failed;
use super::{Omitted, Page, Query, QueryKind, Request, Scope, Selection, elapsed, joined, labelled, measured, named, quoted, severity_name};
use crate::metrics::{Point, families, points};
use crate::signals::attributes::{json, labels};
use crate::signals::{Severity, timestamp};
use crate::storage::database::UnixNanos;
use crate::storage::records::{hex_identifier, record_time, span_extent};
use crate::storage::{StoreError, TelemetryStore, decode_stored_batch};
use crate::{Batch, ServiceIdentity, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchFilter {
    pub signal: Option<Signal>,
    pub metric: Option<String>,
    pub trace: Option<Uuid>,
    pub severity: Option<Severity>,
    pub contains: Option<String>,
    #[serde_as(as = "Option<PickFirst<(_, DisplayFromStr)>>")]
    pub before: Option<i64>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct StoredBatch {
    pub sequence: i64,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub received: Timestamp,
    pub batch: Batch,
    pub traces: BTreeSet<String>,
}

impl fmt::Display for StoredBatch {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let logs = self.batch.log_records().map(|(resource, log)| {
            let body = log.body.as_ref().map_or_default(|body| json(body).to_string());
            let said = joined(" ", [body, labelled(&labels(&log.attributes))]);
            let line = joined(" · ", [level(log).unwrap_or_default().to_owned(), log.event_name.clone(), said, named("trace", hex_identifier::<16>(&log.trace_id))]);
            (record_time(log, self.received), resource, line)
        });
        let spans = self.batch.spans().map(|(resource, span)| {
            let [start, end] = span_extent(span, self.received);
            let took = if start < end { elapsed(end.duration_since(start).as_nanos(), Direction::Auto) } else { String::new() };
            let failed = if is_failed(span) { "failed".to_owned() } else { String::new() };
            let message = quoted(span.status.as_ref().map(|status| status.message.as_str()).filter(|message| !message.is_empty()));
            (start, resource, joined(" · ", [span.name.clone(), took, failed, message, named("trace", hex_identifier::<16>(&span.trace_id))]))
        });
        let readings = self.batch.metrics().flat_map(|(resource, metric)| points(metric).flat_map(Point::readings).map(move |reading| (resource, reading)));
        let readings = readings.map(|(resource, reading)| {
            let line = joined(" · ", [joined(" ", [reading.name.to_string(), labelled(&reading.labels())]), measured(reading.value, reading.unit)]);
            (timestamp(reading.point.time_unix_nano).unwrap_or(self.received), resource, line)
        });
        write!(out, "{} · {} · {}", self.sequence, self.received, self.batch.signal())?;
        logs.chain(spans).chain(readings).try_for_each(|(at, resource, line)| write!(out, "\n    {}", joined(" · ", [at.to_string(), ServiceIdentity::read(resource).to_string(), line])))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Request for Query<BatchFilter> {
    type Response = Page<StoredBatch>;

    const KIND: QueryKind = QueryKind::Batches;

    async fn answer(&self, store: &TelemetryStore, now: Timestamp) -> Result<Page<StoredBatch>, StoreError> {
        let mut scope = store.scope(self, now, self.filter.trace, None).await?;
        let limit = self.limit().get() as usize;
        let mut records = scope.batches(&self.filter)?.take(limit.saturating_add(1)).try_collect::<Vec<_>>().await?;
        let has_earlier = records.len() > limit;
        records.truncate(limit);
        let omitted = records.last().filter(|_| has_earlier).map(|earliest| Omitted::Before(earliest.sequence));
        Ok(Page { omitted, ..scope.page(records, 0) })
    }
}

impl Scope<'_> {
    pub(super) fn batches<'scope>(&'scope mut self, filter: &'scope BatchFilter) -> Result<impl Stream<Item = Result<StoredBatch, StoreError>> + Send + 'scope, StoreError> {
        let (snapshot, selection) = (&mut self.snapshot, &self.selection);
        let trace = filter.trace.iter().map(|trace| trace.simple().to_string()).collect::<Vec<_>>();
        let metrics = filter.metric.iter().flat_map(|metric| families(metric)).map(hex::encode).collect::<Vec<_>>();
        let keys = [trace, metrics].into_iter().filter(|keys| !keys.is_empty()).map(|keys| format!("(\"{}\")", keys.join("\" OR \""))).reduce(|first, second| format!("{first} AND {second}"));
        let rows = sqlx::query(include_str!("batches.sql")).bind(selection.parameters(filter)?);
        let rows = rows.bind(keys.map(|keys| format!("keys : ({keys})"))).bind(filter.severity.map(|least| least as i32));
        Ok(rows.fetch(&mut **snapshot).err_into::<StoreError>().try_filter_map(move |row| ready(filter.matching(selection, &row))))
    }
}

impl BatchFilter {
    fn matching(&self, selection: &Selection<'_>, stored: &SqliteRow) -> Result<Option<StoredBatch>, StoreError> {
        let (mut batch, received) = (decode_stored_batch(stored)?, stored.try_get::<UnixNanos, _>("received")?.into());
        let (Json(sources), Json(spoken)) = (stored.try_get::<Json<BTreeSet<usize>>, _>("sources")?, stored.try_get::<Json<BTreeSet<usize>>, _>("positions")?);
        let trace = self.trace.map(|trace| trace.simple().to_string());
        let rows = batch.rows(received);
        let selected = rows.iter().enumerate().filter(|(position, row)| {
            sources.contains(&row.source)
                && row.first <= selection.until
                && row.last >= selection.since
                && selection.route.is_none_or(|route| row.matches_route(route))
                && (self.contains.is_none() || spoken.contains(position))
                && trace.as_ref().is_none_or(|trace| row.traces.contains(trace))
                && self.severity.is_none_or(|least| row.severity.is_some_and(|severity| severity >= least as i32))
                && self.metric.as_deref().is_none_or(|metric| families(metric).any(|name| row.metric == Some(name)))
        });
        let (positions, traces) = selected.map(|(position, row)| (position, &row.traces)).unzip::<_, _, BTreeSet<_>, Vec<_>>();
        let traces = traces.into_iter().flatten().cloned().collect();
        let mut position = 0..;
        batch.retain(|| position.next().is_some_and(|position| positions.contains(&position)));
        Ok((!positions.is_empty()).then_some(StoredBatch { sequence: stored.try_get("sequence")?, received, batch, traces }))
    }
}

fn level(log: &LogRecord) -> Option<&str> { Some(log.severity_text.as_str()).filter(|name| !name.is_empty()).or_else(|| severity_name(log.severity_number)) }
