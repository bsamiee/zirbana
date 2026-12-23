use core::cmp::Ordering;
use core::ops::RangeInclusive;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, DEPLOYMENT_ID, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE};
use serde::Serialize;

use crate::otlp::{Batch, Signal};
use crate::records::{Service, first_span, string_attribute, timestamp, trace_id};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct ExceptionIdentity {
    #[serde(flatten)]
    resource: Service,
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

impl ExceptionGroup {
    #[cfg(feature = "history")]
    pub(super) fn kind(&self) -> &str { &self.identity.kind }
}

pub fn exceptions<'input>(batches: impl IntoIterator<Item = (Timestamp, &'input Batch)>, range: RangeInclusive<Timestamp>) -> Vec<ExceptionGroup> {
    let mut groups = Exceptions::default();
    let mut seen = HashSet::new();
    batches.into_iter().for_each(|(received, batch)| {
        batch.logs().for_each(|(resource, log)| {
            let at = Batch::log_time(log, received);
            range.contains(&at).then(|| groups.record(resource, &log.attributes, &log.trace_id, at, Signal::Logs));
        });
        batch.spans().filter(|(_, span)| first_span(&mut seen, span)).for_each(|(resource, span)| {
            groups.span(resource, span, &range);
        });
    });
    groups.groups().collect()
}

#[derive(Default)]
pub(super) struct Exceptions(BTreeMap<ExceptionIdentity, ExceptionGroup>);

impl Exceptions {
    pub(super) fn record(&mut self, resource: &[KeyValue], attrs: &[KeyValue], trace: &[u8], at: Timestamp, signal: Signal) -> bool { self.insert(resource, attrs, &[], trace, at, signal) }

    fn insert(&mut self, resource: &[KeyValue], attrs: &[KeyValue], context: &[KeyValue], trace: &[u8], at: Timestamp, signal: Signal) -> bool {
        let read = |key| non_empty(attrs, key);
        let Some(kind) = read(EXCEPTION_TYPE) else { return false };
        let code = |key| read(key).or_else(|| non_empty(context, key));
        let (function, file) = (code(CODE_FUNCTION_NAME), code(CODE_FILE_PATH));
        let frame = (function.is_none() && file.is_none()).then(|| first_frame(read(EXCEPTION_STACKTRACE)?)).flatten();
        let identity =
            ExceptionIdentity { resource: Service::read(resource), kind: kind.to_owned(), function: function.map(str::to_owned), file: file.map(str::to_owned), frame: frame.map(str::to_owned) };
        let trace = trace_id(trace).map(|id| id.to_string());
        let deployment = || non_empty(resource, DEPLOYMENT_ID).map(str::to_owned);
        let message = || read(EXCEPTION_MESSAGE).map(str::to_owned);
        let group = match self.0.entry(identity.clone()) {
            Entry::Vacant(slot) => slot.insert(ExceptionGroup {
                identity,
                first: at,
                last: at,
                span_events: 0,
                log_records: 0,
                latest_trace: trace,
                message: message(),
                first_deployment: deployment(),
            }),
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

    pub(super) fn groups(self) -> impl Iterator<Item = ExceptionGroup> { self.0.into_values() }

    pub(super) fn span(&mut self, resource: &[KeyValue], span: &Span, range: &RangeInclusive<Timestamp>) -> bool {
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
