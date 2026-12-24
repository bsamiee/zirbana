use std::collections::{BTreeMap, BTreeSet};

use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME};
use serde::Serialize;
use sqlx::{Executor, QueryBuilder};
use sqlx_sqlite::Sqlite;

use super::exceptions::{is_failed, span_id};
use super::records::trace_id;
use super::{Page, Query, Selection, ServiceIdentity, StoreError, TelemetryStore, nanoseconds};
use crate::signals::{attribute, text, timestamp};

// --- [VALUES] --------------------------------------------------------------------------

const PRECISION_BITS: u32 = 7;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, sqlx::FromRow)]
pub struct Route {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub identity: ServiceIdentity,
    pub kind: String,
    #[serde(rename = "route")]
    #[sqlx(rename = "route")]
    pub endpoint: Option<String>,
    pub method: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RouteStatistics {
    #[serde(flatten)]
    pub route: Route,
    pub deployment: Option<String>,
    pub version: Option<String>,
    #[serde(flatten)]
    pub latency: Latency,
}

#[derive(Debug, Serialize)]
pub struct RouteComparison {
    #[serde(flatten)]
    pub route: Route,
    pub current: Option<Latency>,
    pub baseline: Option<Latency>,
    pub change: Option<RouteChange>,
}

#[derive(Debug, Serialize)]
pub struct RouteChange {
    pub p50_ns: i128,
    pub p95_ns: i128,
    pub p99_ns: i128,
    pub error_rate: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Latency {
    pub requests: u64,
    pub failed: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
}

#[derive(Debug, Default)]
struct Distribution {
    failed: u64,
    buckets: BTreeMap<u64, u64>,
}

#[derive(Debug, Serialize)]
pub(crate) struct RequestRecord {
    trace: Option<String>,
    span: Option<String>,
    ended: i64,
    kind: &'static str,
    route: Option<String>,
    method: Option<String>,
    duration_bucket: u64,
    failed: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl RequestRecord {
    pub(super) fn from_span(span: &Span) -> Option<Self> {
        let read = |key| text(&span.attributes, key);
        let (kind, route, method) = match span.kind() {
            SpanKind::Server if read(HTTP_REQUEST_METHOD).is_some() || attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE).is_some() => ("http", read(HTTP_ROUTE), read(HTTP_REQUEST_METHOD)),
            SpanKind::Server if read(RPC_METHOD).is_some() || read("rpc.service").is_some() =>
                ("rpc", read("rpc.service").or_else(|| read(RPC_SYSTEM_NAME)).or_else(|| read("rpc.system")), read(RPC_METHOD)),
            SpanKind::Consumer if read(MESSAGING_DESTINATION_NAME).is_some() || read(MESSAGING_OPERATION_NAME).is_some() =>
                ("messaging", read(MESSAGING_DESTINATION_NAME), read(MESSAGING_OPERATION_NAME)),
            _ => return None,
        };
        let elapsed = span.end_time_unix_nano.checked_sub(span.start_time_unix_nano).filter(|_| span.start_time_unix_nano != 0)?;
        Some(Self {
            trace: trace_id(&span.trace_id).map(|id| id.to_string()),
            span: span_id(&span.span_id).map(|id| id.to_string()),
            ended: nanoseconds(timestamp(span.end_time_unix_nano)?),
            kind,
            route: route.map(str::to_owned),
            method: method.map(str::to_owned),
            duration_bucket: bucket(elapsed),
            failed: is_failed(span),
        })
    }
}

impl TelemetryStore {
    pub async fn latencies(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let selection = query.window(now)?;
        let Some(readers) = &self.readers else { return Ok(selection.page(Vec::new())) };
        let series = Self::distributions(readers, &selection, |route, deployment, version| (route, deployment, version)).await?;
        let count = series.len();
        let records = series.into_iter().filter_map(|((route, deployment, version), held)| Some(RouteStatistics { route, deployment, version, latency: held.latency()? }));
        Ok(selection.limited_page(count, records))
    }

    pub async fn compare(&self, query: &Query, baseline_deployment: String, now: Timestamp) -> Result<Page<RouteComparison>, StoreError> {
        query.deployment.as_ref().ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        let selection = query.window(now)?;
        let earlier = Query { deployment: Some(baseline_deployment), ..query.clone() }.window(now)?;
        let Some(readers) = &self.readers else { return Ok(selection.page(Vec::new())) };
        let mut snapshot = readers.begin().await?;
        let current = Self::distributions(&mut *snapshot, &selection, |route, _, _| route).await?;
        let before = Self::distributions(&mut *snapshot, &earlier, |route, _, _| route).await?;
        let latency = |routes: &BTreeMap<Route, Distribution>, route| routes.get(route).and_then(Distribution::latency);
        let named = current.keys().chain(before.keys()).collect::<BTreeSet<_>>();
        let count = named.len();
        let records = named.into_iter().map(|route| {
            let (current, baseline) = (latency(&current, route), latency(&before, route));
            let change = current.zip(baseline).map(|(current, baseline)| {
                let delta = |new, old| i128::from(new) - i128::from(old);
                RouteChange {
                    p50_ns: delta(current.p50_ns, baseline.p50_ns),
                    p95_ns: delta(current.p95_ns, baseline.p95_ns),
                    p99_ns: delta(current.p99_ns, baseline.p99_ns),
                    error_rate: current.error_rate() - baseline.error_rate(),
                }
            });
            RouteComparison { route: route.clone(), current, baseline, change }
        });
        Ok(selection.limited_page(count, records))
    }

    async fn distributions<'connection, Key: Ord>(
        connection: impl Executor<'connection, Database = Sqlite>,
        selection: &Selection,
        key: impl Fn(Route, Option<String>, Option<String>) -> Key,
    ) -> Result<BTreeMap<Key, Distribution>, StoreError> {
        #[derive(sqlx::FromRow)]
        struct Counted {
            #[sqlx(flatten)]
            route: Route,
            deployment: Option<String>,
            version: Option<String>,
            duration_bucket: u64,
            requests: u64,
            failed: u64,
        }
        let mut select = QueryBuilder::new(
            "WITH selected AS (
                 SELECT record.*, resource.namespace, resource.service, resource.environment, resource.deployment, resource.version,
                        row_number() OVER (PARTITION BY record.trace, record.span, iif(record.trace IS NULL OR record.span IS NULL, record.rowid, NULL)
                                           ORDER BY record.batch DESC, record.rowid) AS occurrence
                 FROM telemetry_request AS record ",
        );
        selection.push_records(&mut select, "ended");
        let rows = select
            .push(
                ") SELECT namespace, service, environment, kind, route, method, deployment, version, duration_bucket, count(*) AS requests, sum(failed) AS failed
                 FROM selected WHERE occurrence = 1 GROUP BY namespace, service, environment, kind, route, method, deployment, version, duration_bucket",
            )
            .build_query_as::<Counted>()
            .fetch(connection);
        let series = rows.try_fold(BTreeMap::<_, Distribution>::new(), async |mut series, Counted { route, deployment, version, duration_bucket, requests, failed }| {
            let held = series.entry(key(route, deployment, version)).or_default();
            held.failed += failed;
            *held.buckets.entry(duration_bucket).or_default() += requests;
            Ok(series)
        });
        Ok(series.await?)
    }
}

impl Latency {
    #[expect(clippy::cast_precision_loss, reason = "Error rates are floating-point fractions")]
    fn error_rate(self) -> f64 { self.failed as f64 / self.requests as f64 }
}

impl Distribution {
    fn latency(&self) -> Option<Latency> {
        let requests = self.buckets.values().sum::<u64>();
        let quantile = |percent: u64| {
            let mut remaining = (u128::from(requests) * u128::from(percent)).div_ceil(100);
            self.buckets.iter().find_map(|(&bucket, &count)| {
                let count = u128::from(count);
                let is_last = remaining <= count;
                remaining = remaining.saturating_sub(count);
                is_last.then(|| longest(bucket))
            })
        };
        Some(Latency { requests, failed: self.failed, p50_ns: quantile(50)?, p95_ns: quantile(95)?, p99_ns: quantile(99)? })
    }
}

fn bucket(nanos: u64) -> u64 {
    let shift = nanos.bit_width().saturating_sub(PRECISION_BITS + 1);
    (u64::from(shift) << PRECISION_BITS) + (nanos >> shift)
}

const fn longest(bucket: u64) -> u64 {
    let shift = (bucket >> PRECISION_BITS).saturating_sub(1);
    let shortest = (bucket - (shift << PRECISION_BITS)) << shift;
    shortest + ((1 << shift) - 1)
}
