use core::{fmt, future::ready, iter, time::Duration};
use std::collections::BTreeMap;

use futures::TryStreamExt;
use jiff::{Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Metric, metric::Data};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME, SERVER_ADDRESS,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::errors::is_failed;
use super::{Page, Query, QueryKind, Request, elapsed, joined, named};
use crate::ServiceIdentity;
use crate::signals::attributes::{attribute, labels, text};
use crate::storage::{StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouteFilter {
    pub baseline: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServiceFilter {
    pub trace: Option<Uuid>,
    pub baseline: Option<String>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct RouteStatistics {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub service: ServiceIdentity,
    pub kind: String,
    pub route: Option<String>,
    pub method: Option<String>,
    #[sqlx(json(nullable))]
    pub latency: Option<Latency>,
    #[sqlx(json(nullable))]
    pub baseline: Option<Latency>,
    #[sqlx(json(nullable))]
    pub change: Option<LatencyChange>,
}

impl fmt::Display for RouteStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let service = &self.service;
        let origin = ServiceIdentity { deployment: None, ..service.clone() }.to_string();
        let route = [Some(&origin), Some(&self.kind), self.method.as_ref(), self.route.as_ref()].into_iter().flatten();
        let change = self.change.map(|LatencyChange { p50_ns, p95_ns, p99_ns, error_rate }| {
            format!("change {}, error rate {:+.2} percentage points", percentiles([p50_ns, p95_ns, p99_ns], Direction::ForceSign), 100.0 * error_rate)
        });
        let parts = [
            joined(" ", route.cloned()),
            named("deployment", service.deployment.as_ref()),
            named("version", service.version.as_ref()),
            self.latency.map_or_else(|| "no measured requests".to_owned(), timing),
            named("baseline", self.baseline.map(timing)),
            change.unwrap_or_default(),
        ];
        out.write_str(&joined(" · ", parts))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latency {
    pub requests: u64,
    pub failed: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LatencyChange {
    pub p50_ns: i64,
    pub p95_ns: i64,
    pub p99_ns: i64,
    pub error_rate: f64,
}

#[derive(Serialize)]
pub(in crate::storage) struct HistogramRow<'batch> {
    labels: BTreeMap<String, serde_json::Value>,
    recorded: bool,
    empty: bool,
    buckets: Buckets<&'batch [f64], &'batch [u64]>,
}

impl<'batch> HistogramRow<'batch> {
    pub(in crate::storage) fn from_metric(metric: &'batch Metric, index: usize) -> Option<Self> {
        let ("route.request.duration", Some(Data::Histogram(histogram))) = (metric.name.as_str(), &metric.data) else { return None };
        let point = histogram.data_points.get(index)?;
        Some(Self {
            labels: labels(&point.attributes),
            recorded: point.flags & DataPointFlags::NoRecordedValueMask as u32 == 0,
            empty: point.count == 0 && point.bucket_counts.is_empty(),
            buckets: Buckets {
                start: point.start_time_unix_nano,
                delta: histogram.aggregation_temporality() == AggregationTemporality::Delta,
                bounds: &point.explicit_bounds,
                counts: &point.bucket_counts,
            },
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Buckets<Bounds = Vec<f64>, Counts = Vec<u64>> {
    start: u64,
    delta: bool,
    bounds: Bounds,
    counts: Counts,
}

#[derive(sqlx::FromRow)]
struct Measurement {
    #[sqlx(flatten)]
    service: ServiceIdentity,
    route: String,
    method: Option<String>,
    revision: Option<String>,
    failed: bool,
    #[sqlx(json(nullable))]
    current: Option<Buckets>,
    #[sqlx(json(nullable))]
    previous: Option<Buckets>,
    total: u64,
}

#[derive(Default)]
struct Traffic {
    bounds: Vec<f64>,
    buckets: Vec<u64>,
    failed: u64,
}

impl Traffic {
    fn add(&mut self, point: Buckets, previous: Option<Buckets>, failed: bool) -> Result<(), StoreError> {
        if self.buckets.is_empty() {
            self.bounds.clone_from(&point.bounds);
            self.buckets.resize(self.bounds.len() + 1, 0);
        }
        let shape = (self.bounds.as_slice(), self.buckets.len());
        let compatible = |sample: &Buckets| (sample.bounds.as_slice(), sample.counts.len()) == shape;
        (compatible(&point) && previous.as_ref().is_none_or(compatible)).ok_or_else(|| StoreError::Query("route latency histograms have incompatible buckets".to_owned()))?;
        let continued = previous.filter(|prior| prior.counts.iter().zip(&point.counts).all(|(before, now)| before <= now));
        let prior_counts = continued.into_iter().flat_map(|prior| prior.counts).chain(iter::repeat(0));
        self.buckets.iter_mut().zip(point.counts.into_iter().zip(prior_counts)).for_each(|(bucket, (count, prior))| {
            let increase = count.saturating_sub(prior);
            *bucket = bucket.saturating_add(increase);
            self.failed = self.failed.saturating_add(increase * u64::from(failed));
        });
        Ok(())
    }

    fn latency(&self) -> Option<Latency> {
        let nanos = |bound: &f64| u64::try_from(Duration::try_from_secs_f64(*bound).ok()?.as_nanos()).ok();
        let edges = iter::once(Some(0)).chain(self.bounds.iter().map(nanos)).collect::<Option<Vec<_>>>()?;
        let totals = self.buckets.iter().scan(0, |total, count| {
            *total += u128::from(*count);
            Some(*total)
        });
        let totals = totals.collect::<Vec<_>>();
        let requests = *totals.last().filter(|requests| **requests > 0 && !self.bounds.is_empty())?;
        let percentile = |percent: u128| {
            let rank = requests * percent;
            let bucket = totals.partition_point(|total| total * 100 < rank);
            let before = bucket.checked_sub(1).and_then(|prior| totals.get(prior)).copied().unwrap_or_default();
            match edges.get(bucket..)? {
                [lower, upper, ..] => {
                    let share = u128::from(upper.checked_sub(*lower)?).checked_mul(rank - before * 100)? / ((totals.get(bucket)? - before) * 100);
                    lower.checked_add(u64::try_from(share).ok()?)
                }
                [open] => Some(*open),
                [] => None,
            }
        };
        Some(Latency { requests: u64::try_from(requests).ok()?, failed: self.failed, p50_ns: percentile(50)?, p95_ns: percentile(95)?, p99_ns: percentile(99)? })
    }
}

impl Latency {
    #[expect(clippy::cast_precision_loss, reason = "Error rates are fractions of request counts")]
    fn change(self, baseline: Self) -> LatencyChange {
        let delta = |now: u64, before: u64| now.cast_signed().saturating_sub(before.cast_signed());
        let rate = |total: Self| total.failed as f64 / total.requests as f64;
        LatencyChange { p50_ns: delta(self.p50_ns, baseline.p50_ns), p95_ns: delta(self.p95_ns, baseline.p95_ns), p99_ns: delta(self.p99_ns, baseline.p99_ns), error_rate: rate(self) - rate(baseline) }
    }
}

#[derive(Debug, Serialize)]
pub(in crate::storage) struct RequestRow<'batch> {
    kind: &'static str,
    pub(in crate::storage) route: Option<&'batch str>,
    pub(in crate::storage) server: Option<&'batch str>,
    method: Option<&'batch str>,
    failed: bool,
}

impl<'batch> RequestRow<'batch> {
    pub(in crate::storage) fn from_span(span: &'batch Span) -> Option<Self> {
        let read = |key| text(&span.attributes, key);
        let (kind, route, method) = match span.kind() {
            SpanKind::Server if read(HTTP_REQUEST_METHOD).is_some() || read(HTTP_ROUTE).is_some() || attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE).is_some() =>
                ("http", read(HTTP_ROUTE), read(HTTP_REQUEST_METHOD)),
            SpanKind::Server if read(RPC_METHOD).is_some() || read("rpc.service").is_some() =>
                ("rpc", read("rpc.service").or_else(|| read(RPC_SYSTEM_NAME)).or_else(|| read("rpc.system")), read(RPC_METHOD)),
            SpanKind::Consumer if read(MESSAGING_DESTINATION_NAME).is_some() || read(MESSAGING_OPERATION_NAME).is_some() =>
                ("messaging", read(MESSAGING_DESTINATION_NAME), read(MESSAGING_OPERATION_NAME)),
            _ => return None,
        };
        let is_timed = span.start_time_unix_nano != 0 && span.start_time_unix_nano <= span.end_time_unix_nano;
        is_timed.then(|| Self { kind, route, server: read(SERVER_ADDRESS), method, failed: is_failed(span) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Request for Query<ServiceFilter> {
    type Response = Page<RouteStatistics>;

    const KIND: QueryKind = QueryKind::Services;

    async fn answer(&self, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let mut scope = store.scope(self, now, self.filter.trace, self.filter.baseline.as_deref()).await?;
        let rows = sqlx::query(include_str!("services.sql")).bind(scope.selection.parameters(&self.filter)?).fetch_all(&mut *scope.snapshot).await?;
        scope.page_of_rows(&rows)
    }
}

impl Request for Query<RouteFilter> {
    type Response = Page<RouteStatistics>;

    const KIND: QueryKind = QueryKind::Routes;

    async fn answer(&self, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let RouteFilter { baseline } = &self.filter;
        let mut scope = store.scope(self, now, None, baseline.as_deref()).await?;
        let measurements = sqlx::query_as::<_, Measurement>(include_str!("routes.sql")).bind(scope.selection.parameters(&self.filter)?).fetch(&mut *scope.snapshot);
        let measured = measurements.err_into::<StoreError>().try_fold((BTreeMap::<_, BTreeMap<_, Traffic>>::new(), 0), |(mut routes, _), measurement| {
            let Measurement { service, route, method, revision, failed, current, previous, total } = measurement;
            let traffic = routes.entry((service, route, method)).or_default().entry(revision).or_default();
            let added = current.map(|point| traffic.add(point, previous, failed)).transpose();
            ready(added.map(|_| (routes, total)))
        });
        let (routes, total) = measured.await?;
        let records = routes.into_iter().map(|((service, route, method), traffic)| {
            let latency = traffic.get(&service.deployment).and_then(Traffic::latency);
            let compared = baseline.as_ref().and_then(|_| traffic.get(baseline)).and_then(Traffic::latency);
            let change = latency.zip(compared).map(|(current, earlier)| current.change(earlier));
            RouteStatistics { service, kind: "ingress".to_owned(), route: Some(route), method, latency, baseline: compared, change }
        });
        Ok(scope.page(records.collect(), total))
    }
}

fn timing(Latency { requests, failed, p50_ns, p95_ns, p99_ns }: Latency) -> String { format!("{failed} of {requests} requests failed · {}", percentiles([p50_ns, p95_ns, p99_ns], Direction::Auto)) }

fn percentiles(nanos: [impl Into<i128>; 3], direction: Direction) -> String {
    let [p50, p95, p99] = nanos.map(|duration| elapsed(duration.into(), direction));
    format!("p50 {p50}, p95 {p95}, p99 {p99}")
}
