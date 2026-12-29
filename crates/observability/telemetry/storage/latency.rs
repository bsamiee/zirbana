use core::{cmp::Ordering, iter::repeat, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, DataPointFlags, Metric, metric::Data};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME, SERVER_ADDRESS,
};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, types::Json};

use super::errors::is_failed;
use super::records::labels;
use super::{MATCHED, Page, Query, ServiceIdentity, StoreError, TelemetryStore, UnixNanos};
use crate::signals::{attribute, text};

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

#[derive(Serialize)]
pub(super) struct HistogramRow<'batch> {
    labels: BTreeMap<String, serde_json::Value>,
    recorded: bool,
    empty: bool,
    buckets: Buckets<&'batch [f64], &'batch [u64]>,
}

impl<'batch> HistogramRow<'batch> {
    pub(super) fn from_metric(metric: &'batch Metric, index: usize) -> Option<Self> {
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
    omitted: u64,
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
        let prior_counts = continued.into_iter().flat_map(|prior| prior.counts).chain(repeat(0));
        self.buckets.iter_mut().zip(point.counts.into_iter().zip(prior_counts)).for_each(|(bucket, (count, prior))| {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn routes(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        (query.baseline.is_none() || query.deployment.is_some()).ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        let (_, stated, [since, until]) = query.applied(now, &["baseline"])?;
        let sql = format!(
            "WITH samples AS (
                 SELECT sample.id, resource, sample.first AS at, namespace, service, environment, deployment AS revision,
                        coalesce(?1 ->> 'deployment', deployment) AS deployment,
                        (attributes ->> 'server.address') || (attributes ->> 'http.route') AS route,
                        histogram ->> 'labels' AS labels, histogram ->> 'recorded' AS recorded, histogram ->> 'empty' AS empty,
                        row_number() OVER (PARTITION BY resource, histogram ->> 'labels', sample.first ORDER BY received DESC, sample.id DESC) AS recency
                 FROM telemetry_record AS sample JOIN telemetry_resource ON telemetry_resource.id = sample.resource JOIN telemetry_batch ON sequence = batch
                 WHERE histogram IS NOT NULL AND sample.first BETWEEN ?1 ->> 'since' AND ?1 ->> 'until' AND received <= ?2 AND {MATCHED}
                     AND nullif(attributes ->> 'server.address', '') IS NOT NULL AND nullif(attributes ->> 'http.route', '') IS NOT NULL
                     AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (attributes ->> 'http.route', (attributes ->> 'server.address') || (attributes ->> 'http.route')))
             ), observed AS (
                 SELECT *, min(at) OVER (PARTITION BY resource) AS earliest, nullif(labels ->> 'method', '') AS method
                 FROM samples WHERE recency = 1 AND recorded
             ), intervals AS (
                 SELECT *, lag(id) OVER series AS preceding,
                        dense_rank() OVER (ORDER BY namespace, service, environment, deployment, route, method) AS position
                 FROM observed WHERE NOT empty WINDOW series AS (PARTITION BY resource, labels ORDER BY at)
             ), ranked AS (
                 SELECT *, max(position) OVER () AS total FROM intervals
             ), selected AS (
                 SELECT namespace, service, environment, deployment, revision, ranked.route, ranked.method, labels, at, earliest, total,
                        sample.histogram ->> 'buckets' AS buckets, prior.first AS prior, prior.histogram ->> 'buckets' AS previous
                 FROM ranked JOIN telemetry_record AS sample ON sample.id = ranked.id
                 LEFT JOIN telemetry_record AS prior ON prior.id = preceding WHERE position <= ?1 ->> 'limit'
             )
             SELECT namespace, service, environment, deployment, revision, route, method, coalesce(labels ->> 'code' LIKE '5%', FALSE) AS failed,
                    iif(at > earliest OR buckets ->> 'delta' OR buckets ->> 'start' BETWEEN max(1, ?1 ->> 'since') AND at, buckets, NULL) AS current,
                    iif(buckets ->> 'delta' OR previous ->> 'delta' OR buckets ->> 'start' BETWEEN prior + 1 AND at, NULL, previous) AS previous,
                    max(0, total - (?1 ->> 'limit')) AS omitted
             FROM selected"
        );
        let mut snapshot = self.indexed_snapshot().await?;
        let mut readings = sqlx::query_as::<_, Measurement>(AssertSqlSafe(sql)).bind(Json(stated)).bind(UnixNanos::from(now)).fetch(&mut *snapshot);
        let mut routes = BTreeMap::<_, BTreeMap<_, Traffic>>::new();
        let mut omitted = None;
        while let Some(Measurement { service, route, method, revision, failed, current, previous, omitted: rest }) = readings.try_next().await? {
            omitted = NonZero::new(rest);
            let traffic = routes.entry((service, route, method)).or_default().entry(revision).or_default();
            current.map(|point| traffic.add(point, previous, failed)).transpose()?;
        }
        let records = routes
            .into_iter()
            .map(|((service, route, method), traffic)| {
                let latency = traffic.get(&service.deployment).and_then(Traffic::latency);
                let baseline = query.baseline.as_ref().and_then(|_| traffic.get(&query.baseline)).and_then(Traffic::latency);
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
