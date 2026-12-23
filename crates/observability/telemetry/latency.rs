use std::collections::{BTreeMap, HashSet};

use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ID, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, RPC_METHOD, RPC_SYSTEM_NAME, SERVICE_VERSION,
};
use serde::Serialize;

use crate::resources::{ServiceIdentity, attribute, string_attribute};
use crate::signals::timestamp;
use crate::storage::{Page, Query, QueryKind, StoreError, TelemetryStore};
use crate::traces::{is_failed, is_first_span};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Route {
    #[serde(flatten)]
    pub identity: ServiceIdentity,
    pub kind: &'static str,
    #[serde(rename = "route")]
    pub endpoint: Option<String>,
    pub method: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RouteStatistics {
    #[serde(flatten)]
    pub route: Route,
    pub deployment: Option<String>,
    pub version: Option<String>,
    pub requests: usize,
    pub failed: usize,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    #[serde(skip)]
    pub(crate) distribution: LatencyDistribution,
}

#[derive(Debug, Default)]
pub(crate) struct LatencyDistribution {
    pub(crate) requests: usize,
    failed: usize,
    durations: BTreeMap<u64, usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn latencies(&self, query: &Query, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let selection = query.window(QueryKind::Services, now)?;
        let mut seen = HashSet::new();
        let mut groups = BTreeMap::<_, LatencyDistribution>::new();
        self.selected(now, &selection)
            .try_for_each(|record| {
                record
                    .batch
                    .spans()
                    .filter(|(_, span)| is_first_span(&mut seen, span))
                    .filter_map(|(resource, span)| {
                        timestamp(span.end_time_unix_nano).filter(|at| selection.range.contains(at))?;
                        let endpoint = |key| string_attribute(&span.attributes, key).filter(|value| !value.is_empty());
                        let (kind, route, method) = match span.kind() {
                            SpanKind::Server if endpoint(HTTP_REQUEST_METHOD).is_some() || attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE).is_some() =>
                                ("http", endpoint(HTTP_ROUTE), endpoint(HTTP_REQUEST_METHOD)),
                            SpanKind::Server if endpoint(RPC_METHOD).is_some() || endpoint("rpc.service").is_some() =>
                                ("rpc", endpoint("rpc.service").or_else(|| endpoint(RPC_SYSTEM_NAME)).or_else(|| endpoint("rpc.system")), endpoint(RPC_METHOD)),
                            SpanKind::Consumer if endpoint(MESSAGING_DESTINATION_NAME).is_some() || endpoint(MESSAGING_OPERATION_NAME).is_some() =>
                                ("messaging", endpoint(MESSAGING_DESTINATION_NAME), endpoint(MESSAGING_OPERATION_NAME)),
                            _ => return None,
                        };
                        let duration = span.end_time_unix_nano.checked_sub(span.start_time_unix_nano).filter(|_| span.start_time_unix_nano != 0)?;
                        let route = Route { identity: ServiceIdentity::from_resource(resource), kind, endpoint: route.map(str::to_owned), method: method.map(str::to_owned) };
                        let attr = |key| string_attribute(resource, key).map(str::to_owned);
                        Some(((route, attr(DEPLOYMENT_ID), attr(SERVICE_VERSION)), (duration, is_failed(span))))
                    })
                    .for_each(|(series, (duration, failed))| groups.entry(series).or_default().record(duration, failed));
                core::future::ready(Ok(()))
            })
            .await?;
        let records = groups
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
    fn record(&mut self, elapsed: u64, failed: bool) {
        self.requests += 1;
        self.failed += usize::from(failed);
        *self.durations.entry(elapsed).or_default() += 1;
    }

    pub(crate) fn include(&mut self, sibling: &Self) {
        self.requests += sibling.requests;
        self.failed += sibling.failed;
        sibling.durations.iter().for_each(|(&elapsed, &count)| *self.durations.entry(elapsed).or_default() += count);
    }

    pub(crate) fn percentiles(&self) -> Option<[u64; 3]> {
        (self.requests > 0).then_some(())?;
        let ranks = [50_usize, 95, 99].map(|percent| (self.requests / 100) * percent + ((self.requests % 100) * percent).div_ceil(100));
        let mut seen = 0;
        let mut ordered = self.durations.iter().peekable();
        let [median, p95, p99] = ranks.map(|rank| {
            while let Some((&elapsed, &count)) = ordered.peek().copied() {
                if seen + count >= rank {
                    return Some(elapsed);
                }
                seen += count;
                ordered.next();
            }
            None
        });
        Some([median?, p95?, p99?])
    }

    #[expect(clippy::cast_precision_loss, reason = "Error rates are floating-point ratios")]
    pub(crate) fn error_rate(&self) -> Option<f64> { (self.requests > 0).then_some(self.failed as f64 / self.requests as f64) }
}
