use jiff::Timestamp;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME};
use serde::{Deserialize, Serialize};

use super::errors::is_failed;
use super::{Page, Query, RECORD, ServiceIdentity, StoreError, TelemetryStore};
use crate::signals::{attribute, text};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct RouteStatistics {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub service: ServiceIdentity,
    pub kind: String,
    pub route: Option<String>,
    pub method: Option<String>,
    pub deployment: Option<String>,
    pub version: Option<String>,
    #[sqlx(json(nullable))]
    pub latency: Option<Latency>,
    #[sqlx(json(nullable))]
    pub baseline: Option<Latency>,
    #[sqlx(json(nullable))]
    pub change: Option<LatencyChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latency {
    pub requests: u64,
    pub failed: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LatencyChange {
    pub p50_ns: i64,
    pub p95_ns: i64,
    pub p99_ns: i64,
    pub error_rate: f64,
}

#[derive(Debug, Serialize)]
pub(super) struct RequestRow<'batch> {
    kind: &'static str,
    route: Option<&'batch str>,
    method: Option<&'batch str>,
    failed: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'batch> RequestRow<'batch> {
    pub(super) fn from_span(span: &'batch Span) -> Option<Self> {
        let read = |key| text(&span.attributes, key);
        let (kind, route, method) = match span.kind() {
            SpanKind::Server if read(HTTP_REQUEST_METHOD).is_some() || attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE).is_some() => ("http", read(HTTP_ROUTE), read(HTTP_REQUEST_METHOD)),
            SpanKind::Server if read(RPC_METHOD).is_some() || read("rpc.service").is_some() =>
                ("rpc", read("rpc.service").or_else(|| read(RPC_SYSTEM_NAME)).or_else(|| read("rpc.system")), read(RPC_METHOD)),
            SpanKind::Consumer if read(MESSAGING_DESTINATION_NAME).is_some() || read(MESSAGING_OPERATION_NAME).is_some() =>
                ("messaging", read(MESSAGING_DESTINATION_NAME), read(MESSAGING_OPERATION_NAME)),
            _ => return None,
        };
        let is_timed = span.start_time_unix_nano != 0 && span.start_time_unix_nano <= span.end_time_unix_nano;
        is_timed.then(|| Self { kind, route, method, failed: is_failed(span) })
    }
}

impl TelemetryStore {
    pub async fn latencies(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        (query.baseline.is_none() || query.deployment.is_some()).ok_or_else(|| StoreError::Query("a comparison names both deployments".to_owned()))?;
        self.page(
            query,
            now,
            "SELECT kind, route, method, failed, record.last - record.first AS duration, namespace, service, environment, deployment, iif(?1 ->> 'baseline' IS NULL, version, NULL) AS version,
                    json_array(namespace, service, environment, kind, route, method, iif(?1 ->> 'baseline' IS NULL, version, NULL)) AS identity
             FROM telemetry_latest AS record",
            "kind IS NOT NULL AND record.last BETWEEN ?1 ->> 'since' AND ?1 ->> 'until'",
            &[&RECORD, &[("baseline", "TRUE")]],
            "ranked AS (
                 SELECT *, row_number() OVER (whole ORDER BY duration) AS rank, count(*) OVER whole AS requests FROM selected WINDOW whole AS (PARTITION BY identity, deployment)
             ), timed AS (
                 SELECT *, json_object('requests', requests, 'failed', sum(failed), 'p50_ns', min(duration) FILTER (WHERE rank * 100 >= requests * 50),
                                       'p95_ns', min(duration) FILTER (WHERE rank * 100 >= requests * 95), 'p99_ns', min(duration) FILTER (WHERE rank * 100 >= requests * 99)) AS timing
                 FROM ranked GROUP BY identity, deployment
             ), compared AS (
                 SELECT namespace, service, environment, kind, route, method, ifnull(?1 ->> 'deployment', deployment) AS deployment, version,
                        max(timing) FILTER (WHERE ?1 ->> 'baseline' IS NULL OR deployment = ?1 ->> 'deployment') AS latency, max(timing) FILTER (WHERE deployment = ?1 ->> 'baseline') AS baseline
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
