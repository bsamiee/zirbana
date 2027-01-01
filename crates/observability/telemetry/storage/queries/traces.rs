use core::{cmp::Reverse, convert::identity, fmt, future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, types::Json};
use sqlx_sqlite::SqliteRow;
use uuid::Uuid;

use super::errors::{Exception, is_failed, nonempty};
use super::{Page, Query, elapsed, field, label_list, line, severity_name};
use crate::ServiceIdentity;
use crate::signals::timestamp;
use crate::storage::database::UnixNanos;
use crate::storage::records::{body, hex_identifier, json, labels, record_time, span_extent};
use crate::storage::{StoreError, TelemetryStore, decode_stored_batch};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraceFilter {
    pub trace: Option<Uuid> = None,
}

impl TraceFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<Trace>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, query.after).await?;
        let stored = sqlx::query(include_str!("traces.sql")).bind(Json(&selection)).fetch(&mut *snapshot);
        let read = stored.err_into::<StoreError>().and_then(|row| ready(records(&row))).try_collect::<Vec<_>>().await?;
        let total = read.first().map_or_default(|(total, _)| *total);
        let traces = read.into_iter().flat_map(|(_, records)| records).into_group_map().into_iter().filter_map(|(id, records)| Trace::new(id, records));
        Ok(selection.page(traces.sorted_by_cached_key(|trace| Reverse((end(trace.start, trace.duration_ns), trace.id.clone()))).collect(), total))
    }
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
    fn new(id: String, records: Vec<Either<TraceSpan, TraceEvent>>) -> Option<Self> {
        let (spans, logs): (Vec<_>, Vec<_>) = records.into_iter().partition_map(identity);
        let known = spans.iter().map(|span| span.id.clone()).collect::<BTreeSet<_>>();
        let latest_first = spans.into_iter().sorted_by(|left, right| (right.start, &right.id).cmp(&(left.start, &left.id)));
        let children = latest_first.into_group_map_by(|span| span.parent.clone().filter(|parent| known.contains(parent)));
        let mut children = children.into_iter().collect::<BTreeMap<_, _>>();
        let mut logged = logs.into_iter().into_group_map_by(|event| event.span.clone()).into_iter().collect::<BTreeMap<_, _>>();
        let mut pending = children.remove(&None).into_iter().flatten().map(|root| (0, root)).collect::<Vec<_>>();
        let spans = iter::from_fn(|| {
            let (depth, span) = pending.pop().or_else(|| Some((0, children.values_mut().find_map(Vec::pop)?)))?;
            let own = Some(span.id.clone());
            pending.extend(children.remove(&own).into_iter().flatten().map(|child| (depth + 1, child)));
            let events = in_order(span.events.into_iter().chain(logged.remove(&own).into_iter().flatten()));
            Some(TraceSpan { depth, events, ..span })
        });
        let spans = spans.collect::<Vec<_>>();
        let events = in_order(logged.into_values().flatten());
        let extents = spans.iter().map(|span| (span.start, end(span.start, span.duration_ns))).chain(events.iter().map(|event| (event.at, event.at)));
        let (start, last) = extents.reduce(|(first, last), (began, ended)| (first.min(began), last.max(ended)))?;
        Some(Self { id, start, duration_ns: nanos_between(start, last), spans, events })
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let failed = self.spans.iter().filter(|span| span.failed).count();
        let took = elapsed(SignedDuration::from_nanos(self.duration_ns.cast_signed()), Direction::Auto);
        out.write_str(&line([self.start.to_string(), format!("trace {}", self.id), took, format!("{failed} of {} spans failed", self.spans.len())]))?;
        self.spans.iter().try_for_each(|span| span.write(out, None))?;
        self.events.iter().try_for_each(|event| event.write(out, 4, None))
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
    pub(super) fn new(resource: &[KeyValue], span: &Span, received: Timestamp) -> Self {
        let ([start, end], service) = (span_extent(span, received), ServiceIdentity::read(resource));
        let events = span.events.iter().map(|event| TraceEvent {
            at: timestamp(event.time_unix_nano).unwrap_or(end),
            service: service.clone(),
            name: nonempty(&event.name),
            exception: Exception::read(&event.attributes, &span.attributes, None),
            attributes: labels(&event.attributes),
            ..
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

    pub(super) fn write(&self, out: &mut fmt::Formatter<'_>, trace: Option<String>) -> fmt::Result {
        let indent = 4 + 2 * self.depth as usize;
        let parts = [
            Some(self.start.to_string()),
            Some(self.name.clone()),
            Some(elapsed(SignedDuration::from_nanos(self.duration_ns.cast_signed()), Direction::Auto)),
            self.failed.then(|| "failed".to_owned()),
            self.message.as_deref().map(|message| Value::from(message).to_string()),
            Some(self.service.to_string()),
            field("trace", trace),
        ];
        write!(out, "\n{:indent$}{}", "", line(parts))?;
        self.events.iter().try_for_each(|event| event.write(out, indent + 2, None))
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
    pub severity: Option<i32> = None,
    pub level: Option<String> = None,
    pub span: Option<String> = None,
    pub body: Option<Value> = None,
    pub exception: Option<Exception>,
    pub attributes: BTreeMap<String, Value>,
}

impl TraceEvent {
    pub(super) fn new(resource: &[KeyValue], log: &LogRecord, received: Timestamp) -> Self {
        let said = body(log);
        let exception = Exception::read(&log.attributes, &[], said.as_deref());
        Self {
            at: record_time(log, received),
            service: ServiceIdentity::read(resource),
            name: nonempty(&log.event_name),
            severity: Some(log.severity_number),
            level: nonempty(&log.severity_text).or_else(|| severity_name(log.severity_number).map(str::to_owned)),
            span: hex_identifier::<8>(&log.span_id),
            body: log.body.as_ref().map(json).filter(|body| !body.is_null()),
            exception,
            attributes: labels(&log.attributes),
        }
    }

    pub(super) fn write(&self, out: &mut fmt::Formatter<'_>, indent: usize, trace: Option<String>) -> fmt::Result {
        let thrown = self.exception.as_ref();
        let mut attributes = self.attributes.clone();
        let stacktrace = attributes.remove(EXCEPTION_STACKTRACE);
        attributes.retain(|name, _| ![EXCEPTION_TYPE, EXCEPTION_MESSAGE].contains(&name.as_str()));
        let parts = [
            Some(self.at.to_string()),
            self.level.clone(),
            self.name.clone(),
            self.body.as_ref().map(Value::to_string),
            thrown.and_then(|thrown| thrown.kind.clone()),
            thrown.and_then(|thrown| thrown.message.as_deref()).map(|message| Value::from(message).to_string()),
            thrown.map(Exception::place),
            Some(label_list(&attributes)),
            Some(self.service.to_string()),
            field("trace", trace),
        ];
        write!(out, "\n{:indent$}{}", "", line(parts))?;
        let stacktrace = stacktrace.as_ref().and_then(Value::as_str).unwrap_or_default();
        stacktrace.lines().try_for_each(|line| write!(out, "\n{:1$}{line}", "", indent + 2))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn records(row: &SqliteRow) -> Result<(u64, Vec<(String, Either<TraceSpan, TraceEvent>)>), StoreError> {
    let (Json(positions), received) = (row.try_get("positions")?, row.try_get::<UnixNanos, _>("received")?.into());
    let batch = decode_stored_batch(row)?.with_records(&positions);
    let spans = batch.spans().map(|(resource, span)| (hex::encode(&span.trace_id), Either::Left(TraceSpan::new(resource, span, received))));
    let logs = batch.log_records().map(|(resource, log)| (hex::encode(&log.trace_id), Either::Right(TraceEvent::new(resource, log, received))));
    Ok((row.try_get("total")?, spans.chain(logs).collect()))
}

fn in_order(events: impl IntoIterator<Item = TraceEvent>) -> Vec<TraceEvent> { events.into_iter().sorted_by_key(|event| event.at).collect() }
fn end(start: Timestamp, duration_ns: u64) -> Timestamp { start.saturating_add(Duration::from_nanos(duration_ns)).unwrap_or(Timestamp::MAX) }
fn nanos_between(start: Timestamp, end: Timestamp) -> u64 { u64::try_from(end.duration_since(start).as_nanos()).unwrap_or_default() }
