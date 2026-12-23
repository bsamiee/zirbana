use std::collections::BTreeMap;

use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME};
use serde::Serialize;
use sqlx::QueryBuilder;

use crate::resources::{ServiceIdentity, attribute, string_attribute};
use crate::signals::timestamp;
use crate::storage::{Page, Query, QueryKind, StoreError, TelemetryStore, nanoseconds};
use crate::traces::{is_failed, span_id, trace_id};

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
    pub requests: u64,
    pub failed: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    #[serde(skip)]
    pub(crate) distribution: LatencyDistribution,
}

#[derive(Debug, Default)]
pub(crate) struct LatencyDistribution {
    pub(crate) requests: u64,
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
    pub(crate) fn from_span(span: &Span) -> Option<Self> {
        let read = |key| string_attribute(&span.attributes, key).filter(|value| !value.is_empty());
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
        let selection = query.window(QueryKind::Services, now)?;
        let Some(readers) = self.readers() else { return Ok(selection.page(Vec::new())) };
        let mut select = QueryBuilder::new(
            "SELECT namespace, service, environment, kind, route, method, deployment, version, duration_bucket, count(*) AS requests, sum(failed) AS failed FROM telemetry_request AS record ",
        );
        selection.push_records(&mut select, "ended");
        let series = select
            .push(" GROUP BY namespace, service, environment, kind, route, method, deployment, version, duration_bucket")
            .build_query_as::<Counted>()
            .fetch(readers)
            .try_fold(BTreeMap::<_, LatencyDistribution>::new(), async |mut series, Counted { route, deployment, version, duration_bucket, requests, failed }| {
                series.entry((route, deployment, version)).or_default().include(&LatencyDistribution { requests, failed, buckets: BTreeMap::from([(duration_bucket, requests)]) });
                Ok(series)
            })
            .await?;
        let records = series
            .into_iter()
            .map(|((route, deployment, version), distribution)| {
                let [p50_ns, p95_ns, p99_ns] = distribution.percentiles().unwrap_or_default();
                let LatencyDistribution { requests, failed, .. } = distribution;
                RouteStatistics { route, deployment, version, requests, failed, p50_ns, p95_ns, p99_ns, distribution }
            })
            .collect();
        Ok(selection.page(records))
    }
}

impl LatencyDistribution {
    pub(crate) fn include(&mut self, sibling: &Self) {
        self.requests += sibling.requests;
        self.failed += sibling.failed;
        sibling.buckets.iter().for_each(|(&bucket, &count)| *self.buckets.entry(bucket).or_default() += count);
    }

    pub(crate) fn percentiles(&self) -> Option<[u64; 3]> {
        let mut seen = 0;
        let mut ends = self.buckets.iter().map(|(&bucket, &count)| {
            seen += count;
            (seen, bucket)
        });
        let mut last = ends.next()?;
        [50, 95, 99].try_map(|percent| {
            let rank = (self.requests * percent).div_ceil(100);
            while last.0 < rank {
                last = ends.next()?;
            }
            Some(longest(last.1))
        })
    }

    #[expect(clippy::cast_precision_loss, reason = "Error rates are floating-point ratios")]
    pub(crate) fn error_rate(&self) -> Option<f64> { (self.requests > 0).then_some(self.failed as f64 / self.requests as f64) }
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
