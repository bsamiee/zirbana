use core::cmp::Ordering;
use core::fmt;
use core::ops::RangeInclusive;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, DEPLOYMENT_ID, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE};
use serde::Serialize;

use crate::logs::record_time;
use crate::resources::{ServiceIdentity, string_attribute};
use crate::signals::{Batch, Signal, timestamp};
use crate::traces::{is_failed, is_first_span, trace_id};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct ExceptionIdentity {
    #[serde(flatten)]
    resource: ServiceIdentity,
    kind: String,
    function: Option<String>,
    file: Option<String>,
    frame: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ExceptionGroup {
    #[serde(flatten)]
    identity: ExceptionIdentity,
    pub first: Timestamp,
    pub last: Timestamp,
    pub span_events: usize,
    pub log_records: usize,
    pub latest_trace: Option<String>,
    pub message: Option<String>,
    pub first_deployment: Option<String>,
}

#[derive(Debug, Default)]
struct Exceptions(BTreeMap<ExceptionIdentity, ExceptionGroup>);

#[derive(Debug, Serialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum ErrorEvent {
    Exception(Box<ExceptionGroup>),
    FailedSpan { at: Timestamp, resource: Vec<KeyValue>, span: Box<Span> },
    ErrorLog { at: Timestamp, resource: Vec<KeyValue>, log: Box<LogRecord> },
}

#[derive(Debug)]
pub struct ErrorEvents {
    range: RangeInclusive<Timestamp>,
    limit: usize,
    count: usize,
    seen: HashSet<(TraceId, SpanId)>,
    exceptions: Exceptions,
    latest: BTreeMap<(Timestamp, usize), ErrorEvent>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EVENTS]

impl ErrorEvents {
    #[must_use]
    pub fn new(range: RangeInclusive<Timestamp>, limit: usize) -> Self { Self { range, limit, count: 0, seen: HashSet::new(), exceptions: Exceptions::default(), latest: BTreeMap::new() } }

    pub fn record(&mut self, received: Timestamp, batch: &Batch) {
        batch.logs().for_each(|(resource, log)| {
            let at = record_time(log, received);
            if self.range.contains(&at) && !self.exceptions.record(resource, &log.attributes, &log.trace_id, at, Signal::Logs) && log.severity_number >= i32::from(SeverityNumber::Error) {
                self.add(at, || ErrorEvent::ErrorLog { at, resource: resource.to_vec(), log: Box::new(log.clone()) });
            }
        });
        batch.spans().for_each(|(resource, span)| {
            if is_first_span(&mut self.seen, span) && !self.exceptions.span(resource, span, &self.range) && is_failed(span) {
                let at = timestamp(span.end_time_unix_nano).or_else(|| timestamp(span.start_time_unix_nano)).unwrap_or(received);
                self.range.contains(&at).then(|| self.add(at, || ErrorEvent::FailedSpan { at, resource: resource.to_vec(), span: Box::new(span.clone()) }));
            }
        });
    }

    #[must_use]
    pub fn finish(mut self) -> (Vec<ErrorEvent>, usize) {
        core::mem::take(&mut self.exceptions).groups().for_each(|group| self.add(group.last, || ErrorEvent::Exception(Box::new(group))));
        let omitted = self.count - self.latest.len();
        (self.latest.into_values().rev().collect(), omitted)
    }

    fn add(&mut self, at: Timestamp, event: impl FnOnce() -> ErrorEvent) {
        self.count += 1;
        let key = (at, self.count);
        if self.latest.len() < self.limit || self.latest.first_key_value().is_some_and(|(first, _)| key > *first) {
            self.latest.insert(key, event());
            (self.latest.len() > self.limit).then(|| self.latest.pop_first());
        }
    }
}

impl fmt::Display for ErrorEvent {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exception(group) => write!(out, "{} · {} · {} span events and {} log records", group.last, group.identity.kind, group.span_events, group.log_records),
            Self::FailedSpan { at, span, .. } => write!(out, "{at} · failed span {}", span.name),
            Self::ErrorLog { at, log, .. } => {
                let severity = Some(log.severity_text.as_str()).filter(|text| !text.is_empty()).unwrap_or_else(|| log.severity_number().as_str_name());
                let detail = Some(log.event_name.as_str())
                    .filter(|text| !text.is_empty())
                    .or_else(|| match log.body.as_ref()?.value.as_ref()? {
                        Value::StringValue(text) if !text.is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .unwrap_or("log");
                write!(out, "{at} · {severity} {detail}")
            }
        }
    }
}

// --- [GROUPS]

impl ExceptionGroup {
    pub fn from_batches<'input>(batches: impl IntoIterator<Item = (Timestamp, &'input Batch)>, range: RangeInclusive<Timestamp>) -> Vec<Self> {
        let mut groups = Exceptions::default();
        let mut seen = HashSet::new();
        batches.into_iter().for_each(|(received, batch)| {
            batch.logs().for_each(|(resource, log)| {
                let at = record_time(log, received);
                range.contains(&at).then(|| groups.record(resource, &log.attributes, &log.trace_id, at, Signal::Logs));
            });
            batch.spans().filter(|(_, span)| is_first_span(&mut seen, span)).for_each(|(resource, span)| {
                groups.span(resource, span, &range);
            });
        });
        groups.groups().collect()
    }
}

impl Exceptions {
    fn record(&mut self, resource: &[KeyValue], attrs: &[KeyValue], trace: &[u8], at: Timestamp, signal: Signal) -> bool { self.insert(resource, attrs, &[], trace, at, signal) }

    fn insert(&mut self, resource: &[KeyValue], attrs: &[KeyValue], context: &[KeyValue], trace: &[u8], at: Timestamp, signal: Signal) -> bool {
        let read = |key| non_empty(attrs, key);
        let Some(kind) = read(EXCEPTION_TYPE) else { return false };
        let code = |key| read(key).or_else(|| non_empty(context, key));
        let (function, file) = (code(CODE_FUNCTION_NAME), code(CODE_FILE_PATH));
        let frame = (function.is_none() && file.is_none()).then(|| first_frame(read(EXCEPTION_STACKTRACE)?)).flatten();
        let identity = ExceptionIdentity {
            resource: ServiceIdentity::from_resource(resource),
            kind: kind.to_owned(),
            function: function.map(str::to_owned),
            file: file.map(str::to_owned),
            frame: frame.map(str::to_owned),
        };
        let trace = trace_id(trace).map(|id| id.to_string());
        let deployment = || non_empty(resource, DEPLOYMENT_ID).map(str::to_owned);
        let message = || read(EXCEPTION_MESSAGE).map(str::to_owned);
        let group = match self.0.entry(identity.clone()) {
            Entry::Vacant(slot) =>
                slot.insert(ExceptionGroup { identity, first: at, last: at, span_events: 0, log_records: 0, latest_trace: trace, message: message(), first_deployment: deployment() }),
            Entry::Occupied(slot) => {
                let group = slot.into_mut();
                match at.cmp(&group.first) {
                    Ordering::Less => {
                        group.first = at;
                        group.first_deployment = deployment();
                    }
                    Ordering::Equal if group.first_deployment.is_none() => group.first_deployment = deployment(),
                    Ordering::Equal | Ordering::Greater => {}
                }
                match (at, &trace).cmp(&(group.last, &group.latest_trace)) {
                    Ordering::Greater => {
                        group.last = at;
                        group.latest_trace = trace;
                        group.message = message();
                    }
                    Ordering::Equal if group.message.is_none() => group.message = message(),
                    Ordering::Less | Ordering::Equal => {}
                }
                group
            }
        };
        group.log_records += usize::from(signal == Signal::Logs);
        group.span_events += usize::from(signal == Signal::Traces);
        true
    }

    fn groups(self) -> impl Iterator<Item = ExceptionGroup> { self.0.into_values() }

    fn span(&mut self, resource: &[KeyValue], span: &Span, range: &RangeInclusive<Timestamp>) -> bool {
        span.events
            .iter()
            .filter(|event| event.name == "exception")
            .filter_map(|event| {
                let at = timestamp(event.time_unix_nano).or_else(|| timestamp(span.end_time_unix_nano)).or_else(|| timestamp(span.start_time_unix_nano))?;
                range.contains(&at).then_some((event, at))
            })
            .fold(false, |recorded, (event, at)| self.insert(resource, &event.attributes, &span.attributes, &span.trace_id, at, Signal::Traces) | recorded)
    }
}

fn non_empty<'attributes>(attributes: &'attributes [KeyValue], key: &str) -> Option<&'attributes str> { string_attribute(attributes, key).filter(|value| !value.is_empty()) }

fn first_frame(stacktrace: &str) -> Option<&str> {
    let mut lines = stacktrace.lines().map(str::trim);
    lines.clone().find(|line| line.starts_with("at ")).or_else(|| lines.rfind(|line| line.starts_with("File ")))
}
