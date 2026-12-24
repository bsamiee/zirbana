use std::collections::BTreeSet;

use jiff::Timestamp;
use opentelemetry::trace::TraceId;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HOST_NAME, SERVICE_NAME, SERVICE_NAMESPACE, SERVICE_VERSION};
use serde::Serialize;

use super::exceptions::ErrorRecord;
use super::latency::RequestRecord;
use super::{Selection, ServiceIdentity, nanoseconds};
use crate::signals::{metric_points, record_time, text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Record {
    fn index(&self, resource: &mut ResourceRecord, position: u64, received: Timestamp);

    fn narrow(&mut self, selection: &Selection, received: Timestamp, trace: &mut impl FnMut(&[u8]) -> bool) -> bool;
}

impl Record for Metric {
    fn index(&self, resource: &mut ResourceRecord, _position: u64, received: Timestamp) {
        let Some(data) = &self.data else { return };
        let point = |nanos, trace: &[u8]| Measurement::new([timestamp(nanos).unwrap_or(received); 2], trace);
        metric_points!(data, series => resource.measurements.extend(series.data_points.iter().flat_map(|held| {
            core::iter::once(point(held.time_unix_nano, &[])).chain(held.exemplars.iter().map(move |sample| point(held.time_unix_nano, &sample.trace_id)))
        })), series => resource.measurements.extend(series.data_points.iter().map(|held| point(held.time_unix_nano, &[]))));
    }

    fn narrow(&mut self, selection: &Selection, received: Timestamp, trace: &mut impl FnMut(&[u8]) -> bool) -> bool {
        let dated = |nanos| selection.overlaps([timestamp(nanos).unwrap_or(received); 2]);
        self.data.as_mut().is_some_and(|data| {
            metric_points!(data, series => retain(&mut series.data_points, |point| {
                dated(point.time_unix_nano) && (retain(&mut point.exemplars, |sample| trace(&sample.trace_id)) || selection.trace.is_none())
            }), series => selection.trace.is_none() && retain(&mut series.data_points, |point| dated(point.time_unix_nano)))
        })
    }
}

impl Record for LogRecord {
    fn index(&self, resource: &mut ResourceRecord, position: u64, received: Timestamp) {
        resource.measurements.insert(Measurement::new([record_time(self, received); 2], &self.trace_id));
        resource.errors.extend(ErrorRecord::from_log(self, position, received));
    }

    fn narrow(&mut self, selection: &Selection, received: Timestamp, trace: &mut impl FnMut(&[u8]) -> bool) -> bool { selection.overlaps([record_time(self, received); 2]) && trace(&self.trace_id) }
}

impl Record for Span {
    fn index(&self, resource: &mut ResourceRecord, position: u64, received: Timestamp) {
        resource.measurements.insert(Measurement::new(span_range(self, received), &self.trace_id));
        resource.requests.extend(RequestRecord::from_span(self));
        resource.errors.extend(ErrorRecord::from_span(self, position, received));
    }

    fn narrow(&mut self, selection: &Selection, received: Timestamp, trace: &mut impl FnMut(&[u8]) -> bool) -> bool { selection.overlaps(span_range(self, received)) && trace(&self.trace_id) }
}

#[derive(Serialize)]
pub(crate) struct ResourceRecord {
    #[serde(flatten)]
    identity: ServiceIdentity,
    host: Option<String>,
    deployment: Option<String>,
    version: Option<String>,
    measurements: BTreeSet<Measurement>,
    requests: Vec<RequestRecord>,
    errors: Vec<ErrorRecord>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Measurement {
    first: i64,
    last: i64,
    trace: Option<String>,
}

impl Measurement {
    fn new([first, last]: [Timestamp; 2], trace: &[u8]) -> Self { Self { first: nanoseconds(first), last: nanoseconds(last), trace: trace_id(trace).map(|id| id.to_string()) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn time_range(resources: &[ResourceRecord]) -> Option<[i64; 2]> {
    resources.iter().flat_map(|resource| &resource.measurements).map(|point| [point.first, point.last]).reduce(|[first, last], [start, end]| [first.min(start), last.max(end)])
}

impl ResourceRecord {
    pub(crate) fn new<'record, R: Record + 'record>(attributes: &[KeyValue], records: impl Iterator<Item = (&'record R, u64)>, received: Timestamp) -> Self {
        let read = |key| text(attributes, key).map(str::to_owned);
        let mut resource = Self {
            identity: ServiceIdentity { namespace: read(SERVICE_NAMESPACE), name: read(SERVICE_NAME), environment: read(DEPLOYMENT_ENVIRONMENT_NAME) },
            host: read(HOST_NAME),
            deployment: read(DEPLOYMENT_ID),
            version: read(SERVICE_VERSION),
            measurements: BTreeSet::new(),
            requests: Vec::new(),
            errors: Vec::new(),
        };
        for (record, position) in records {
            record.index(&mut resource, position, received);
        }
        resource
    }
}

pub(super) fn trace_id(bytes: &[u8]) -> Option<TraceId> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID) }

pub(crate) fn retain<T>(items: &mut Vec<T>, keep: impl FnMut(&mut T) -> bool) -> bool {
    items.retain_mut(keep);
    !items.is_empty()
}

fn span_range(span: &Span, received: Timestamp) -> [Timestamp; 2] {
    let (start, end) = (timestamp(span.start_time_unix_nano), timestamp(span.end_time_unix_nano));
    let (start, end) = (start.or(end).unwrap_or(received), end.or(start).unwrap_or(received));
    [start.min(end), start.max(end)]
}
