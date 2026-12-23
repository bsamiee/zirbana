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
use super::{Selection, ServiceIdentity};
use crate::signals::{Batch, metric_points, record_time, text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Record {
    fn time_range(&self, received: Timestamp) -> Option<[Timestamp; 2]>;

    fn traces(&self) -> Vec<TraceId>;

    fn narrow(&mut self, selection: &Selection, received: Timestamp) -> bool;

    fn request(&self) -> Option<RequestRecord> { None }

    fn errors(&self, _position: u64, _received: Timestamp) -> Vec<ErrorRecord> { Vec::new() }
}

impl Record for Metric {
    fn time_range(&self, received: Timestamp) -> Option<[Timestamp; 2]> {
        let point = |nanos| [timestamp(nanos).unwrap_or(received); 2];
        metric_points!(self.data.as_ref()?, series => series.data_points.iter().map(|held| point(held.time_unix_nano)).reduce(widen))
    }

    fn traces(&self) -> Vec<TraceId> {
        self.data.as_ref().map_or_default(
            |data| metric_points!(data, series => series.data_points.iter().flat_map(|point| &point.exemplars).filter_map(|sample| trace_id(&sample.trace_id)).collect(), _ => Vec::new()),
        )
    }

    fn narrow(&mut self, selection: &Selection, received: Timestamp) -> bool {
        let dated = |nanos| selection.overlaps([timestamp(nanos).unwrap_or(received); 2]);
        self.data.as_mut().is_some_and(|data| {
            metric_points!(data, series => retain(&mut series.data_points, |point| {
                dated(point.time_unix_nano) && (selection.trace.is_none() || retain(&mut point.exemplars, |sample| selection.traces(&sample.trace_id)))
            }), series => selection.trace.is_none() && retain(&mut series.data_points, |point| dated(point.time_unix_nano)))
        })
    }
}

impl Record for LogRecord {
    fn time_range(&self, received: Timestamp) -> Option<[Timestamp; 2]> { Some([record_time(self, received); 2]) }

    fn traces(&self) -> Vec<TraceId> { trace_id(&self.trace_id).into_iter().collect() }

    fn narrow(&mut self, selection: &Selection, received: Timestamp) -> bool { selection.overlaps([record_time(self, received); 2]) && selection.traces(&self.trace_id) }

    fn errors(&self, position: u64, received: Timestamp) -> Vec<ErrorRecord> { ErrorRecord::from_log(self, position, received).into_iter().collect() }
}

impl Record for Span {
    fn time_range(&self, received: Timestamp) -> Option<[Timestamp; 2]> {
        let (start, end) = (timestamp(self.start_time_unix_nano), timestamp(self.end_time_unix_nano));
        let (start, end) = (start.or(end).unwrap_or(received), end.or(start).unwrap_or(received));
        Some([start.min(end), start.max(end)])
    }

    fn traces(&self) -> Vec<TraceId> { trace_id(&self.trace_id).into_iter().collect() }

    fn narrow(&mut self, selection: &Selection, received: Timestamp) -> bool { self.time_range(received).is_some_and(|range| selection.overlaps(range)) && selection.traces(&self.trace_id) }

    fn request(&self) -> Option<RequestRecord> { RequestRecord::from_span(self) }

    fn errors(&self, position: u64, received: Timestamp) -> Vec<ErrorRecord> { ErrorRecord::from_span(self, position, received) }
}

#[derive(Serialize)]
pub(super) struct ResourceRecord {
    #[serde(flatten)]
    identity: ServiceIdentity,
    host: Option<String>,
    deployment: Option<String>,
    version: Option<String>,
    traces: BTreeSet<String>,
    requests: Vec<RequestRecord>,
    errors: Vec<ErrorRecord>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn time_range(batch: &Batch, received: Timestamp) -> Option<[Timestamp; 2]> {
    batch.groups().into_iter().flat_map(|(_, records)| records).filter_map(|record| record.time_range(received)).reduce(widen)
}

pub(super) fn resources(batch: &Batch, received: Timestamp) -> Vec<ResourceRecord> {
    let mut positions = 0_u64..;
    let resource = |(attributes, records): (&[KeyValue], Vec<&dyn Record>)| {
        let read = |key| text(attributes, key).map(str::to_owned);
        ResourceRecord {
            identity: ServiceIdentity { namespace: read(SERVICE_NAMESPACE), name: read(SERVICE_NAME), environment: read(DEPLOYMENT_ENVIRONMENT_NAME) },
            host: read(HOST_NAME),
            deployment: read(DEPLOYMENT_ID),
            version: read(SERVICE_VERSION),
            traces: records.iter().flat_map(|record| record.traces()).map(|trace| trace.to_string()).collect(),
            requests: records.iter().filter_map(|record| record.request()).collect(),
            errors: records.iter().zip(positions.by_ref()).flat_map(|(record, position)| record.errors(position, received)).collect(),
        }
    };
    batch.groups().into_iter().map(resource).collect()
}

pub(super) fn trace_id(bytes: &[u8]) -> Option<TraceId> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID) }

pub(crate) fn retain<T>(items: &mut Vec<T>, keep: impl FnMut(&mut T) -> bool) -> bool {
    items.retain_mut(keep);
    !items.is_empty()
}

fn widen([first, last]: [Timestamp; 2], [start, end]: [Timestamp; 2]) -> [Timestamp; 2] { [first.min(start), last.max(end)] }
