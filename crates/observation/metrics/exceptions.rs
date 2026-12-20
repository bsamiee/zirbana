use core::ops::RangeInclusive;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::trace::TraceId;
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, DEPLOYMENT_ENVIRONMENT_NAME, EXCEPTION_TYPE, SERVICE_NAME, SERVICE_NAMESPACE};
use serde::{Serialize, Serializer};

use crate::otlp::{Batch, Signal};
use crate::records::{string_attribute, timestamp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ExceptionIdentity<'a> {
    pub namespace: Option<&'a str>,
    pub service: Option<&'a str>,
    pub environment: Option<&'a str>,
    pub kind: &'a str,
    pub function: Option<&'a str>,
    pub file: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct ExceptionGroup<'a> {
    #[serde(flatten)]
    pub identity: ExceptionIdentity<'a>,
    pub first: Timestamp,
    pub last: Timestamp,
    pub span_events: usize,
    pub log_records: usize,
    #[serde(serialize_with = "trace_text")]
    pub latest_trace: Option<TraceId>,
}

pub fn exceptions<'a>(batches: impl IntoIterator<Item = (Timestamp, &'a Batch)>, range: RangeInclusive<Timestamp>) -> Vec<ExceptionGroup<'a>> {
    let mut groups = BTreeMap::<_, ExceptionGroup<'a>>::new();
    batches
        .into_iter()
        .flat_map(|(received, batch)| {
            let logs = batch.logs().map(move |(resource, log)| (resource, &log.attributes, log.trace_id.as_slice(), Batch::log_time(log, received), Signal::Logs));
            let events = batch.spans().flat_map(|(resource, span)| {
                span.events.iter().filter_map(move |event| {
                    let time = timestamp(event.time_unix_nano)?;
                    (event.name == "exception").then_some((resource, &event.attributes, span.trace_id.as_slice(), time, Signal::Traces))
                })
            });
            logs.chain(events)
        })
        .filter(|(_, _, _, at, _)| range.contains(at))
        .for_each(|(resource, attrs, trace, at, signal)| {
            let Some(kind) = string_attribute(attrs, EXCEPTION_TYPE) else { return };
            let trace = <[u8; 16]>::try_from(trace).ok().map(TraceId::from_bytes).filter(|trace| *trace != TraceId::INVALID);
            let identity = ExceptionIdentity {
                namespace: string_attribute(resource, SERVICE_NAMESPACE),
                service: string_attribute(resource, SERVICE_NAME),
                environment: string_attribute(resource, DEPLOYMENT_ENVIRONMENT_NAME),
                kind,
                function: string_attribute(attrs, CODE_FUNCTION_NAME),
                file: string_attribute(attrs, CODE_FILE_PATH),
            };
            let group = groups.entry(identity).or_insert(ExceptionGroup { identity, first: at, last: at, span_events: 0, log_records: 0, latest_trace: trace });
            group.first = group.first.min(at);
            let previous = (group.last, group.latest_trace);
            let recent = (at, trace);
            let (last, latest) = core::cmp::max_by_key(previous, recent, |(at, trace)| (*at, trace.map(TraceId::to_bytes)));
            group.last = last;
            group.latest_trace = latest;
            group.log_records += usize::from(signal == Signal::Logs);
            group.span_events += usize::from(signal == Signal::Traces);
        });
    groups.into_values().collect()
}

fn trace_text<S: Serializer>(trace: &Option<TraceId>, serializer: S) -> Result<S::Ok, S::Error> { trace.map(|trace| trace.to_string()).serialize(serializer) }
