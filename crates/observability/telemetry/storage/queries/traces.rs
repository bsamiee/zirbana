use core::{cmp::Reverse, fmt, future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::EXCEPTION_STACKTRACE;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, types::Json};
use sqlx_sqlite::SqliteRow;
use uuid::Uuid;

use super::errors::{Exception, is_failed, nonempty};
use super::{Filter, Page, Query, QueryKind, Scope, elapsed, list, literal, severity_name};
use crate::ServiceIdentity;
use crate::signals::{attributes::labels, timestamp};
use crate::storage::database::UnixNanos;
use crate::storage::records::{body, hex_identifier, record_time, span_extent};
use crate::storage::{StoreError, TelemetryStore, decode_stored_batch};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraceFilter {
    pub trace: Option<Uuid>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    pub id: String,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub start: Timestamp,
    pub duration_ns: u64,
    pub spans: Vec<TraceSpan>,
    pub events: Vec<TraceEvent>,
}

impl Trace {
    fn new(id: String, TraceRecords { spans: recorded, logs }: TraceRecords) -> Option<Self> {
        let recorded = recorded.into_iter().sorted_by(|left, right| (left.start, &left.id).cmp(&(right.start, &right.id))).collect::<Vec<_>>();
        let positions = recorded.iter().enumerate().rev().map(|(position, span)| (span.id.as_str(), position)).collect::<BTreeMap<_, _>>();
        let locate = |span: Option<&String>| positions.get(span?.as_str()).copied();
        let ranks = depth_first(&recorded.iter().map(|span| locate(span.parent.as_ref())).collect::<Vec<_>>());
        let mut logged = logs.into_iter().map(|(span, event)| (locate(span.as_ref()), event)).into_group_map();
        let events = in_order(logged.remove(&None).unwrap_or_default());
        let ranked = recorded.into_iter().zip(ranks).enumerate().map(|(position, (span, (rank, depth)))| {
            let own = span.events.into_iter().chain(logged.remove(&Some(position)).unwrap_or_default());
            (rank, TraceSpan { depth, events: in_order(own), ..span })
        });
        let spans = ranked.sorted_by_key(|(rank, _)| *rank).map(|(_, span)| span).collect::<Vec<_>>();
        let extents = spans.iter().map(|span| (span.start, end(span.start, span.duration_ns))).chain(events.iter().map(|event| (event.at, event.at)));
        let (start, last) = extents.reduce(|(first, last), (began, ended)| (first.min(began), last.max(ended)))?;
        Some(Self { id, start, duration_ns: nanos_between(start, last), spans, events })
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let failed = self.spans.iter().filter(|span| span.failed).count();
        let spans = format!("{failed} of {} spans failed", self.spans.len());
        out.write_str(&list(" · ", [self.start.to_string(), format!("trace {}", self.id), elapsed(SignedDuration::from_nanos(self.duration_ns.cast_signed()), Direction::Auto), spans]))?;
        self.spans.iter().try_for_each(|span| write!(out, "\n{span}"))?;
        self.events.iter().try_for_each(|event| event.write(out, 4))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSpan {
    pub id: String,
    pub parent: Option<String>,
    pub depth: u32,
    pub name: String,
    pub kind: String,
    #[serde(flatten)]
    pub service: ServiceIdentity,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub start: Timestamp,
    pub duration_ns: u64,
    pub failed: bool,
    pub message: Option<String>,
    pub attributes: BTreeMap<String, Value>,
    pub events: Vec<TraceEvent>,
}

impl TraceSpan {
    fn new(resource: &[KeyValue], span: &Span, received: Timestamp) -> Self {
        let ([start, end], service) = (span_extent(span, received), ServiceIdentity::read(resource));
        let events = span.events.iter().map(|event| TraceEvent {
            at: timestamp(event.time_unix_nano).unwrap_or(end),
            service: service.clone(),
            name: nonempty(&event.name),
            severity: None,
            body: None,
            exception: Exception::read(&event.attributes, &span.attributes, None),
            attributes: labels(&event.attributes),
        });
        let events = events.collect();
        Self {
            id: hex_identifier::<8>(&span.span_id).unwrap_or_default(),
            parent: hex_identifier::<8>(&span.parent_span_id),
            depth: 0,
            name: span.name.clone(),
            kind: span.kind().as_str_name().trim_start_matches("SPAN_KIND_").to_ascii_lowercase(),
            service,
            start,
            duration_ns: nanos_between(start, end),
            failed: is_failed(span),
            message: span.status.as_ref().and_then(|status| nonempty(&status.message)),
            attributes: labels(&span.attributes),
            events,
        }
    }
}

impl fmt::Display for TraceSpan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let indent = 4 + 2 * self.depth as usize;
        let failed = if self.failed { "failed".to_owned() } else { String::new() };
        let took = elapsed(SignedDuration::from_nanos(self.duration_ns.cast_signed()), Direction::Auto);
        write!(out, "{:indent$}{}", "", list(" · ", [self.name.clone(), took, failed, literal(self.message.as_deref()), self.service.to_string()]))?;
        self.events.iter().try_for_each(|event| event.write(out, indent + 2))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEvent {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub at: Timestamp,
    #[serde(flatten)]
    pub service: ServiceIdentity,
    pub name: Option<String>,
    pub severity: Option<i32>,
    pub body: Option<String>,
    pub exception: Option<Exception>,
    pub attributes: BTreeMap<String, Value>,
}

impl TraceEvent {
    fn new(resource: &[KeyValue], log: &LogRecord, received: Timestamp) -> Self {
        let said = body(log);
        let exception = Exception::read(&log.attributes, &[], said.as_deref());
        Self {
            at: record_time(log, received),
            service: ServiceIdentity::read(resource),
            name: nonempty(&log.event_name),
            severity: Some(log.severity_number),
            body: said.map(Into::into),
            exception,
            attributes: labels(&log.attributes),
        }
    }

    fn write(&self, out: &mut fmt::Formatter<'_>, indent: usize) -> fmt::Result {
        let severity = self.severity.and_then(severity_name).unwrap_or_default().to_owned();
        let thrown = self.exception.as_ref().map_or_default(|thrown| list(" · ", [thrown.kind.clone().unwrap_or_default(), literal(thrown.message.as_deref()), thrown.place()]));
        write!(out, "\n{:indent$}{}", "", list(" · ", [self.at.to_string(), severity, self.name.clone().unwrap_or_default(), literal(self.body.as_deref()), thrown]))?;
        let stacktrace = self.attributes.get(EXCEPTION_STACKTRACE).and_then(Value::as_str).unwrap_or_default();
        stacktrace.lines().try_for_each(|line| write!(out, "\n{:1$}{line}", "", indent + 2))
    }
}

#[derive(Default)]
struct TraceRecords {
    spans: Vec<TraceSpan>,
    logs: Vec<(Option<String>, TraceEvent)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Filter for TraceFilter {
    type Record = Trace;

    const KIND: QueryKind = QueryKind::Traces;

    async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<Trace>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, Scope { after: query.after, trace: query.filter.trace, .. }).await?;
        let stored = sqlx::query(include_str!("traces.sql")).bind(selection.parameters(&query.filter)?).fetch(&mut *snapshot);
        let (traces, total) = stored.err_into::<StoreError>().try_fold((BTreeMap::new(), 0), |(traces, _), row| ready(with_batch(traces, &row))).await?;
        let traces = traces.into_iter().filter_map(|(id, records)| Trace::new(id, records));
        Ok(selection.page(traces.sorted_by_cached_key(|trace| Reverse((end(trace.start, trace.duration_ns), trace.id.clone()))).collect(), total))
    }
}

fn with_batch(mut traces: BTreeMap<String, TraceRecords>, row: &SqliteRow) -> Result<(BTreeMap<String, TraceRecords>, u64), StoreError> {
    let (batch, received) = (decode_stored_batch(row)?, row.try_get::<UnixNanos, _>("received")?.into());
    let Json(positions) = row.try_get::<Json<BTreeSet<usize>>, _>("positions")?;
    for (_, (resource, span)) in batch.spans().enumerate().filter(|(position, _)| positions.contains(position)) {
        traces.entry(hex::encode(&span.trace_id)).or_default().spans.push(TraceSpan::new(resource, span, received));
    }
    for (_, (resource, log)) in batch.log_records().enumerate().filter(|(position, _)| positions.contains(position)) {
        traces.entry(hex::encode(&log.trace_id)).or_default().logs.push((hex_identifier::<8>(&log.span_id), TraceEvent::new(resource, log, received)));
    }
    Ok((traces, row.try_get("total")?))
}

fn depth_first(parents: &[Option<usize>]) -> Vec<(usize, u32)> {
    let children = parents.iter().copied().zip(0..parents.len()).rev().into_group_map();
    let roots = children.get(&None).into_iter().flatten().copied();
    let mut pending = (0..parents.len()).rev().chain(roots).map(|root| (root, 0)).collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    let walk = iter::from_fn(|| {
        let (position, depth) = iter::from_fn(|| pending.pop()).find(|(position, _)| visited.insert(*position))?;
        pending.extend(children.get(&Some(position)).into_iter().flatten().map(|child| (*child, depth + 1)));
        Some((position, depth))
    });
    walk.enumerate().map(|(rank, (position, depth))| (position, (rank, depth))).collect::<BTreeMap<_, _>>().into_values().collect()
}

fn in_order(events: impl IntoIterator<Item = TraceEvent>) -> Vec<TraceEvent> { events.into_iter().sorted_by_key(|event| event.at).collect() }

fn end(start: Timestamp, duration_ns: u64) -> Timestamp { start.saturating_add(Duration::from_nanos(duration_ns)).unwrap_or(Timestamp::MAX) }

fn nanos_between(start: Timestamp, end: Timestamp) -> u64 { u64::try_from(end.duration_since(start).as_nanos()).unwrap_or_default() }
