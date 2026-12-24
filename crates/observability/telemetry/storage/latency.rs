use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME};
use serde::Serialize;
use sqlx::{Executor, QueryBuilder, Sqlite};

use super::database::UnixNanos;
use super::exceptions::{is_failed, span_id};
use super::{Page, Query, Selection, ServiceIdentity, StoreError, TelemetryStore};
use crate::signals::{attribute, text, timestamp};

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

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct RouteStatistics {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub route: Route,
    pub deployment: Option<String>,
    pub version: Option<String>,
    #[serde(flatten)]
    #[sqlx(flatten)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Latency {
    pub requests: u64,
    pub failed: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct RequestRow<'batch> {
    position: u64,
    span: Option<String>,
    ended: UnixNanos,
    kind: &'static str,
    route: Option<&'batch str>,
    method: Option<&'batch str>,
    duration: i64,
    failed: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'batch> RequestRow<'batch> {
    pub(super) fn from_span(span: &'batch Span, position: u64) -> Option<Self> {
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
            position,
            span: span_id(&span.span_id).map(|id| id.to_string()),
            ended: timestamp(span.end_time_unix_nano)?.into(),
            kind,
            route,
            method,
            duration: rounded(elapsed),
            failed: is_failed(span),
        })
    }
}

impl TelemetryStore {
    pub async fn latencies(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let selection = query.window(now)?;
        let Some(readers) = self.database.readers() else { return Ok(selection.page(Vec::new())) };
        let routes = Self::routes(readers, &selection, true).await?;
        Ok(selection.limited_page(routes.len(), routes.into_iter()))
    }

    pub async fn compare(&self, query: &Query, baseline_deployment: &str, now: Timestamp) -> Result<Page<RouteComparison>, StoreError> {
        query.deployment.as_ref().ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        let selection = query.window(now)?;
        let earlier = Query { deployment: Some(baseline_deployment.to_owned()), ..query.clone() };
        let earlier = earlier.window(now)?;
        let Some(readers) = self.database.readers() else { return Ok(selection.page(Vec::new())) };
        let mut snapshot = readers.begin().await?;
        let timed = |routes: Vec<RouteStatistics>| routes.into_iter().map(|held| (held.route, held.latency)).collect::<BTreeMap<_, _>>();
        let current = timed(Self::routes(&mut *snapshot, &selection, false).await?);
        let before = timed(Self::routes(&mut *snapshot, &earlier, false).await?);
        let named = current.keys().chain(before.keys()).collect::<BTreeSet<_>>();
        let count = named.len();
        let records = named.into_iter().map(|route| {
            let (current, baseline) = (current.get(route).copied(), before.get(route).copied());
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

    async fn routes<'connection>(connection: impl Executor<'connection, Database = Sqlite>, selection: &Selection<'_>, by_version: bool) -> Result<Vec<RouteStatistics>, StoreError> {
        let mut select = QueryBuilder::new("WITH selected AS (SELECT request.*, resource.namespace, resource.service, resource.environment, resource.deployment, iif(");
        select.push_bind(by_version).push(
            ", resource.version, NULL) AS version,
                        row_number() OVER (PARTITION BY record.trace, request.span, iif(record.trace IS NULL OR request.span IS NULL, record.id, NULL)
                                           ORDER BY record.batch DESC, record.id) AS occurrence
                 FROM telemetry_request AS request JOIN telemetry_record AS record ON record.id = request.record ",
        );
        selection.push(&mut select, ["request.ended"; 2]);
        let routes = select.push(
            "), counted AS (
                 SELECT namespace, service, environment, kind, route, method, deployment, version, duration, count(*) AS requests, sum(failed) AS failed
                 FROM selected WHERE occurrence = 1 GROUP BY namespace, service, environment, kind, route, method, deployment, version, duration
             ), ranked AS (
                 SELECT *, sum(requests) OVER (whole ORDER BY duration) AS reached, sum(requests) OVER whole AS total
                 FROM counted WINDOW whole AS (PARTITION BY namespace, service, environment, kind, route, method, deployment, version)
             )
             SELECT namespace, service, environment, kind, route, method, deployment, version, sum(requests) AS requests, sum(failed) AS failed,
                    min(duration) FILTER (WHERE reached * 100 >= total * 50) AS p50_ns,
                    min(duration) FILTER (WHERE reached * 100 >= total * 95) AS p95_ns,
                    min(duration) FILTER (WHERE reached * 100 >= total * 99) AS p99_ns
             FROM ranked GROUP BY namespace, service, environment, kind, route, method, deployment, version
             ORDER BY namespace, service, environment, kind, route, method, deployment, version",
        );
        Ok(routes.build_query_as().fetch_all(connection).await?)
    }
}

impl Latency {
    #[expect(clippy::cast_precision_loss, reason = "Error rates are floating-point fractions")]
    fn error_rate(self) -> f64 { self.failed as f64 / self.requests as f64 }
}

fn rounded(nanos: u64) -> i64 { i64::try_from(nanos | ((1 << nanos.bit_width().saturating_sub(8)) - 1)).unwrap_or(i64::MAX) }
