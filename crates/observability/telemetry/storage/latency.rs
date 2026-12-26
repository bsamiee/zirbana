use core::{cmp::Ordering, iter::repeat, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, HistogramDataPoint, metric::Data};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ENVIRONMENT_NAME, DEPLOYMENT_ID, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME,
    SERVER_ADDRESS, SERVICE_NAME, SERVICE_NAMESPACE,
};
use serde::{Deserialize, Serialize};

use super::errors::is_failed;
use super::records::labels;
use super::{Page, Query, ServiceIdentity, StoreError, TelemetryStore};
use crate::signals::{Signal, attribute, text, unix_nanos};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Default)]
struct Traffic {
    bounds: Vec<f64>,
    buckets: Vec<u64>,
    failed: u64,
}

impl Traffic {
    fn add(&mut self, point: &HistogramDataPoint, previous: Option<&HistogramDataPoint>) -> Result<(), StoreError> {
        let incompatible = || StoreError::Query("route latency histograms have incompatible buckets".to_owned());
        if self.buckets.is_empty() {
            self.bounds.clone_from(&point.explicit_bounds);
            self.buckets.resize(self.bounds.len() + 1, 0);
        }
        (self.bounds == point.explicit_bounds
            && self.buckets.len() == point.bucket_counts.len()
            && previous.is_none_or(|prior| prior.explicit_bounds == self.bounds && prior.bucket_counts.len() == self.buckets.len()))
        .ok_or_else(incompatible)?;
        let failed = text(&point.attributes, "code").is_some_and(|code| code.starts_with('5'));
        let prior_counts = previous.into_iter().flat_map(|prior| prior.bucket_counts.iter().copied()).chain(repeat(0));
        self.buckets.iter_mut().zip(point.bucket_counts.iter().zip(prior_counts)).for_each(|(bucket, (count, prior))| {
            let increase = count.saturating_sub(prior);
            *bucket = bucket.saturating_add(increase);
            self.failed = self.failed.saturating_add(increase * u64::from(failed));
        });
        Ok(())
    }

    fn latency(&self) -> Option<Latency> {
        let requests = self.buckets.iter().copied().reduce(u64::saturating_add)?;
        let percentile = |percent: u64| {
            let rank = u128::from(requests) * u128::from(percent);
            let nanos = |bound| u64::try_from(Duration::try_from_secs_f64(bound).ok()?.as_nanos()).ok();
            let mut lower = 0_u64;
            let mut before = 0;
            for (&count, &bound) in self.buckets.iter().zip(&self.bounds) {
                let upper = nanos(bound)?;
                let mass = u128::from(count) * 100;
                if rank <= before + mass && mass > 0 {
                    return lower.checked_add(u64::try_from(u128::from(upper.checked_sub(lower)?).checked_mul(rank - before)? / mass).ok()?);
                }
                lower = upper;
                before += mass;
            }
            Some(lower)
        };
        (requests > 0 && !self.bounds.is_empty()).then_some(())?;
        Some(Latency { requests, failed: self.failed, p50_ns: percentile(50)?, p95_ns: percentile(95)?, p99_ns: percentile(99)? })
    }
}

impl Latency {
    #[expect(clippy::cast_precision_loss, reason = "Error rates are fractions of request counts")]
    fn change(self, baseline: Self) -> LatencyChange {
        let delta = |now: u64, before: u64| {
            i64::try_from(i128::from(now) - i128::from(before)).unwrap_or(match now.cmp(&before) {
                Ordering::Less => i64::MIN,
                Ordering::Equal | Ordering::Greater => i64::MAX,
            })
        };
        let rate = |total: Self| total.failed as f64 / total.requests as f64;
        LatencyChange { p50_ns: delta(self.p50_ns, baseline.p50_ns), p95_ns: delta(self.p95_ns, baseline.p95_ns), p99_ns: delta(self.p99_ns, baseline.p99_ns), error_rate: rate(self) - rate(baseline) }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct RequestRow<'batch> {
    kind: &'static str,
    pub(super) route: Option<&'batch str>,
    pub(super) server: Option<&'batch str>,
    method: Option<&'batch str>,
    failed: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'batch> RequestRow<'batch> {
    pub(super) fn from_span(span: &'batch Span) -> Option<Self> {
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

impl TelemetryStore {
    pub async fn routes(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        (query.baseline.is_none() || query.deployment.is_some()).ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        (query.metric.is_none() && query.signal.is_none()).ok_or_else(|| StoreError::Query("route statistics use the route.request.duration metric".to_owned()))?;
        let metrics = Query { signal: Some(Signal::Metrics), metric: Some("route.request.duration".to_owned()), ..query.clone() };
        let mut observations = BTreeMap::new();
        let [since, until] = self
            .stored(&metrics, now, &["signal", "metric", "baseline"], None, |stored| {
                for (resource, metric) in stored.batch.metrics() {
                    let Some(Data::Histogram(histogram)) = &metric.data else { continue };
                    let read = |name| text(resource, name).map(str::to_owned);
                    let Some(route) = text(resource, SERVER_ADDRESS).zip(text(resource, HTTP_ROUTE)).map(|(host, path)| format!("{host}{path}")) else { continue };
                    let deployment = read(DEPLOYMENT_ID);
                    let baseline = query.baseline.is_some() && deployment == query.baseline;
                    let service = ServiceIdentity {
                        namespace: read(SERVICE_NAMESPACE),
                        name: read(SERVICE_NAME),
                        environment: read(DEPLOYMENT_ENVIRONMENT_NAME),
                        deployment: query.deployment.clone().or(deployment),
                        ..ServiceIdentity::default()
                    };
                    let delta = histogram.aggregation_temporality() == AggregationTemporality::Delta;
                    let series = serde_json::to_string(&labels(resource)).unwrap_or_default();
                    let (first, samples) = observations.entry((service, route, baseline, series)).or_insert_with(|| (u64::MAX, BTreeMap::new()));
                    for point in histogram.data_points.iter().filter(|point| point.flags & DataPointFlags::NoRecordedValueMask as u32 == 0) {
                        *first = (*first).min(point.time_unix_nano);
                        if point.bucket_counts.is_empty() && point.count == 0 {
                            continue;
                        }
                        let label = serde_json::to_string(&labels(&point.attributes)).unwrap_or_default();
                        let start = point.start_time_unix_nano;
                        let points = samples.entry((label, start, delta)).or_insert_with(BTreeMap::new);
                        points.entry(point.time_unix_nano).or_insert_with(|| point.clone());
                        if !delta
                            && start > 0
                            && points.len() > 2
                            && let Some(middle) = points.keys().nth(1).copied()
                        {
                            points.remove(&middle);
                        }
                    }
                }
            })
            .await?;
        let mut routes = BTreeMap::<_, [Traffic; 2]>::new();
        let beginning = unix_nanos(since);
        for ((service, route, baseline, _), (first, samples)) in observations {
            for ((_, start, delta), points) in samples {
                let Some((_, earliest)) = points.first_key_value() else { continue };
                let method = text(&earliest.attributes, "method").map(str::to_owned);
                let [current, comparison] = routes.entry((service.clone(), route.clone(), method)).or_default();
                let traffic = if baseline { comparison } else { current };
                let preceding = core::iter::once(None).chain(points.values().map(Some));
                for (point, before) in points.values().zip(preceding) {
                    let began = start > 0 && (beginning..=point.time_unix_nano).contains(&start);
                    if delta || before.is_some() || began || first < point.time_unix_nano {
                        traffic.add(point, before.filter(|earlier| !delta && earlier.count <= point.count))?;
                    }
                }
            }
        }
        let limit = query.limit().get() as usize;
        let omitted = NonZero::new(routes.len().saturating_sub(limit) as u64);
        let records = routes
            .into_iter()
            .take(limit)
            .map(|((service, route, method), traffic)| {
                let [latency, baseline] = traffic.each_ref().map(Traffic::latency);
                let change = latency.zip(baseline).map(|(current, earlier)| current.change(earlier));
                RouteStatistics { service, kind: "ingress".to_owned(), route: Some(route), method, latency, baseline, change }
            })
            .collect();
        Ok(Page { since, until, before: None, omitted, records })
    }

    pub async fn latencies(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        (query.baseline.is_none() || query.deployment.is_some()).ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        self.page(
            query,
            now,
            &["trace", "severity", "contains", "baseline"],
            "selected AS (
                 SELECT kind, coalesce(route, attributes ->> 'http.route') AS route, method, failed, last - first AS duration, namespace, service, environment, deployment,
                        iif(?1 ->> 'baseline' IS NULL, version, NULL) AS version
                 FROM record WHERE kind IS NOT NULL AND last BETWEEN ?1 ->> 'since' AND ?1 ->> 'until'
             ), grouped AS (
                 SELECT *, json_array(namespace, service, environment, kind, route, method, version) AS identity,
                        count(*) AS requests, sum(failed) AS failures, jsonb_group_array(duration ORDER BY duration) AS durations FROM selected GROUP BY identity, deployment
             ), timed AS (
                 SELECT *, json_object('requests', requests, 'failed', failures, 'p50_ns', durations ->> ((requests * 50 + 99) / 100 - 1),
                                       'p95_ns', durations ->> ((requests * 95 + 99) / 100 - 1), 'p99_ns', durations ->> ((requests * 99 + 99) / 100 - 1)) AS timing
                 FROM grouped
             ), compared AS (
                 SELECT namespace, service, environment, kind, route, method, ifnull(?1 ->> 'deployment', deployment) AS deployment, version,
                        max(timing) FILTER (WHERE deployment IS ifnull(?1 ->> 'deployment', deployment)) AS latency, max(timing) FILTER (WHERE deployment = ?1 ->> 'baseline') AS baseline
                 FROM timed GROUP BY identity, iif(?1 ->> 'baseline' IS NULL, deployment, NULL)
             )
             SELECT *, count(*) OVER () AS total, iif(latency IS NULL OR baseline IS NULL, NULL, json_object(
                 'p50_ns', latency ->> 'p50_ns' - baseline ->> 'p50_ns', 'p95_ns', latency ->> 'p95_ns' - baseline ->> 'p95_ns', 'p99_ns', latency ->> 'p99_ns' - baseline ->> 'p99_ns',
                 'error_rate', latency ->> 'failed' * 1.0 / latency ->> 'requests' - baseline ->> 'failed' * 1.0 / baseline ->> 'requests'
             )) AS change
             FROM compared ORDER BY namespace, service, environment, kind, route, method, deployment, version",
        )
        .await
    }
}
