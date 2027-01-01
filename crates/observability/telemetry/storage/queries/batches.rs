use core::{fmt, future::ready, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::{Stream, StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::{common::v1::KeyValue, logs::v1::LogRecord};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, json::JsonString, serde_as};
use sqlx::{Row, Transaction, types::Json, types::Text};
use sqlx_sqlite::{Sqlite, SqliteRow};
use uuid::Uuid;

use super::traces::{TraceEvent, TraceSpan};
use super::{Omitted, Page, Query, Selection, label_list, line, phrase, quantity};
use crate::metrics::{Point, families, points};
use crate::signals::{Severity, timestamp};
use crate::storage::database::UnixNanos;
use crate::storage::records::{attribute_key, attribute_text, hex_identifier, name_key};
use crate::storage::{StoreError, TelemetryStore, decode_stored_batch};
use crate::{Batch, ServiceIdentity, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchFilter {
    pub signal: Option<Signal> = None,
    pub metric: Option<String> = None,
    pub event: Option<String> = None,
    #[serde_as(serialize_as = "JsonString", deserialize_as = "PickFirst<(_, JsonString)>")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String> = BTreeMap::new(),
    pub trace: Option<Uuid> = None,
    pub severity: Option<Severity> = None,
    pub contains: Option<String> = None,
    #[serde_as(as = "Option<PickFirst<(_, DisplayFromStr)>>")]
    pub before: Option<i64> = None,
}

impl BatchFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<StoredBatch>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, query.after).await?;
        let (metric, page_and_next) = (query.filter.metric.as_deref(), (selection.limit.get() as usize).saturating_add(1));
        let page = selection.page(selection.batches(&mut snapshot, &query.filter, metric.as_slice()).take(page_and_next).try_collect().await?, 0);
        let omitted = page.omitted.and(page.records.last()).map(|earliest| Omitted::Before(earliest.sequence));
        Ok(Page { omitted, ..page })
    }

    fn matching(&self, selection: &Selection<'_>, metrics: &[&str], stored: &SqliteRow) -> Result<Option<StoredBatch>, StoreError> {
        let (batch, received) = (decode_stored_batch(stored)?, stored.try_get::<UnixNanos, _>("received")?.into());
        let (Json(sources), Json(spoken)) = (stored.try_get::<Json<BTreeSet<usize>>, _>("sources")?, stored.try_get::<Json<BTreeSet<usize>>, _>("positions")?);
        let trace = self.trace.map(|trace| trace.simple().to_string());
        let rows = batch.rows(received);
        let selected = rows.iter().filter(|row| {
            sources.contains(&row.source)
                && row.first <= selection.until
                && row.last >= selection.since
                && selection.route.is_none_or(|route| row.matches_route(route))
                && (self.contains.is_none() || spoken.contains(&row.position))
                && trace.as_ref().is_none_or(|trace| row.traces.contains(trace))
                && self.severity.is_none_or(|least| row.severity.is_some_and(|severity| severity >= least as i32))
                && (metrics.is_empty() || row.metric.is_some_and(|metric| metrics.contains(&metric)))
                && self.event.as_ref().is_none_or(|event| row.event == Some(event.as_str()))
                && self.attributes.iter().all(|(name, value)| row.attributes.iter().any(|attribute| attribute.key == *name && attribute_text(attribute).as_deref() == Some(value.as_str())))
        });
        let (positions, traces) = selected.map(|row| (row.position, &row.traces)).unzip::<_, _, BTreeSet<_>, Vec<_>>();
        let traces = traces.into_iter().flatten().cloned().collect();
        let batch = batch.with_records(&positions);
        Ok((!positions.is_empty()).then_some(StoredBatch { sequence: stored.try_get("sequence")?, received, batch, traces }))
    }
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
        write!(out, "{} · {} · {}", self.sequence, self.received, self.batch.signal())?;
        self.batch.log_records().try_for_each(|(resource, log)| TraceEvent::new(resource, log, self.received).write(out, 4, hex_identifier::<16>(&log.trace_id)))?;
        self.batch.spans().try_for_each(|(resource, span)| TraceSpan::new(resource, span, self.received).write(out, hex_identifier::<16>(&span.trace_id)))?;
        let mut readings = self.batch.metrics().flat_map(|(resource, metric)| points(metric).flat_map(Point::readings).map(move |reading| (resource, reading)));
        readings.try_for_each(|(resource, reading)| {
            let at = timestamp(reading.point.time_unix_nano).unwrap_or(self.received);
            let parts = [at.to_string(), reading.name.to_string(), label_list(&reading.labels()), quantity(reading.value, reading.unit), ServiceIdentity::read(resource).to_string()];
            write!(out, "\n    {}", line(parts))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Page<StoredBatch> {
    pub fn log_records(&self) -> impl Iterator<Item = (&[KeyValue], &LogRecord)> { self.records.iter().flat_map(|stored| stored.batch.log_records()) }
}

impl Selection<'_> {
    pub(super) fn batches<'selection>(
        &'selection self,
        snapshot: &'selection mut Transaction<'static, Sqlite>,
        filter: &'selection BatchFilter,
        names: &[&'selection str],
    ) -> impl Stream<Item = Result<StoredBatch, StoreError>> + Send + 'selection {
        let metrics = names.iter().copied().flat_map(families).collect::<Vec<_>>();
        let trace = filter.trace.iter().map(|trace| trace.simple().to_string()).collect::<Vec<_>>();
        let events = filter.event.iter().flat_map(|event| iter::once(name_key(event)).chain(filter.attributes.iter().filter_map(|(name, value)| attribute_key(name, value))));
        let alternatives = [trace, metrics.iter().map(|metric| name_key(metric)).collect()].into_iter().filter(|keys| !keys.is_empty());
        let keys = alternatives.chain(events.map(|key| vec![key])).map(|keys| format!("(\"{}\")", keys.join("\" OR \""))).join(" AND ");
        let rows = sqlx::query(include_str!("batches.sql")).bind(Json(self)).bind((!keys.is_empty()).then(|| format!("keys : ({keys})")));
        let rows = rows.bind(filter.severity.map(|least| least as i32)).bind(filter.signal.map(Text)).bind(filter.contains.as_deref().map(phrase));
        rows.fetch(&mut **snapshot).err_into::<StoreError>().try_filter_map(move |row| ready(filter.matching(self, &metrics, &row)))
    }
}
