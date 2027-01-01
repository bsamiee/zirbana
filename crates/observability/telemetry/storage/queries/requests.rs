use core::fmt;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, NETWORK_PROTOCOL_NAME, RPC_METHOD, RPC_RESPONSE_STATUS_CODE, RPC_SYSTEM_NAME,
    SERVER_ADDRESS,
};
use opentelemetry_semantic_conventions::metric::HTTP_CLIENT_REQUEST_DURATION;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use uuid::Uuid;

use super::errors::{is_failed, nonempty};
use super::series::{Increase, Measurement, StoredSeries, origin};
use super::{Page, Query, elapsed, field, line};
use crate::signals::attributes::{attribute, text};
use crate::storage::{StoreError, TelemetryStore};
use crate::{Estimate, Histogram, Outcomes, ServiceIdentity, Traffic};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServiceFilter {
    pub trace: Option<Uuid> = None,
    pub baseline: Option<String> = None,
}

impl ServiceFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, query.after).await?;
        selection.page_of_rows(&sqlx::query(include_str!("services.sql")).bind(Json(&selection)).fetch_all(&mut *snapshot).await?)
    }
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
}

impl fmt::Display for RouteStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ServiceIdentity { deployment, version, .. } = &self.service;
        out.write_str(&line([
            Some(ServiceIdentity { deployment: None, ..self.service.clone() }.to_string()),
            Some([Some(&self.kind), self.method.as_ref(), self.route.as_ref()].into_iter().flatten().join(" ")),
            field("deployment", deployment.as_ref()),
            field("version", version.as_ref()),
            Some(self.latency.map_or_else(|| "no measured requests".to_owned(), |latency| latency.to_string())),
            field("baseline", self.baseline),
            self.latency.zip(self.baseline).map(|(latency, baseline)| latency.change_since(baseline)),
        ]))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Latency {
    #[serde(flatten)]
    pub outcomes: Outcomes,
    pub p50: Option<Estimate>,
    pub p95: Option<Estimate>,
    pub p99: Option<Estimate>,
}

impl Latency {
    pub(super) fn new(Traffic { outcomes, latencies }: Traffic) -> Option<Self> {
        let percentile = |share| latencies.quantile(share).map(|estimate| Estimate { low: estimate.low.or(Some(0.0)), ..estimate });
        (outcomes.total() > 0).then(|| Self { outcomes, p50: percentile(0.50), p95: percentile(0.95), p99: percentile(0.99) })
    }

    const fn percentiles(self) -> [(&'static str, Option<Estimate>); 3] { [("p50", self.p50), ("p95", self.p95), ("p99", self.p99)] }

    fn change_since(self, baseline: Self) -> String {
        let changes = self.percentiles().into_iter().zip(baseline.percentiles()).map(|((name, latest), (_, earlier))| {
            let change = latest.zip(earlier).map(|(latest, earlier)| elapsed(seconds(latest.value - earlier.value), Direction::ForceSign));
            format!("{name} {}", change.as_deref().unwrap_or("unknown"))
        });
        format!("change {}, error rate {:+.2} percentage points", changes.format(", "), 100.0 * (self.outcomes.error_rate() - baseline.outcomes.error_rate()))
    }
}

impl fmt::Display for Latency {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let percentiles = self.percentiles().into_iter().filter_map(|(name, estimate)| Some(format!("{name} {}", duration(estimate?)))).join(", ");
        out.write_str(&line([self.outcomes.to_string(), percentiles]))
    }
}

#[derive(Debug, Serialize)]
pub(in crate::storage) struct RequestRow<'batch> {
    kind: &'static str,
    #[serde(skip)]
    pub(in crate::storage) route: Option<&'batch str>,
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
        is_timed.then(|| Self { kind, route, method, failed: is_failed(span) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MEASUREMENTS]

impl StoredSeries<BTreeMap<Timestamp, Measurement<Histogram>>> {
    pub(super) fn is_forwarded(&self) -> bool { self.name == HTTP_CLIENT_REQUEST_DURATION }

    fn attribute_value(&self, key: &str) -> Option<&Value> { self.attributes.get(key).or_else(|| self.resource.get(key)) }
    pub(super) fn text(&self, key: &str) -> Option<&str> { self.attribute_value(key)?.as_str().filter(|value| !value.is_empty()) }

    pub(super) fn requests(&self, from: Timestamp) -> impl Iterator<Item = (Timestamp, Increase<Traffic>)> {
        const SESSIONS: [&str; 2] = ["websocket", "sse"];
        let (judged, is_session) = (self.judgement(), self.text(NETWORK_PROTOCOL_NAME).is_some_and(|protocol| SESSIONS.contains(&protocol)));
        self.increases(from, Histogram::growth).into_iter().map(move |(at, increase)| {
            let amount = Traffic { outcomes: judged(increase.amount.count()), latencies: if is_session { Histogram::default() } else { increase.amount } };
            (at, Increase { amount, ..increase })
        })
    }

    fn judgement(&self) -> fn(u64) -> Outcomes {
        const SERVER_FAULTS: [&str; 6] = ["UNKNOWN", "DEADLINE_EXCEEDED", "UNIMPLEMENTED", "INTERNAL", "UNAVAILABLE", "DATA_LOSS"];
        let call = self.text(RPC_RESPONSE_STATUS_CODE).map(|status| SERVER_FAULTS.contains(&status));
        let answer = || self.attribute_value(HTTP_RESPONSE_STATUS_CODE).and_then(Value::as_u64).map(|status| status >= 500);
        match call.or_else(answer) {
            Some(true) => |failed| Outcomes { failed, .. },
            None if self.text(RPC_SYSTEM_NAME).is_some() => |unknown| Outcomes { unknown, .. },
            Some(false) | None => |succeeded| Outcomes { succeeded, .. },
        }
    }

    pub(super) fn endpoint(&self, deployment: Option<&str>) -> (ServiceIdentity, Option<String>, Option<String>) {
        let service = origin(&self.resource).program();
        let service = ServiceIdentity { deployment: deployment.map(str::to_owned).or(service.deployment), ..service };
        let address = [SERVER_ADDRESS, HTTP_ROUTE].map(|key| self.text(key).unwrap_or_default()).concat();
        (service, nonempty(&address), self.text(HTTP_REQUEST_METHOD).map(str::to_owned))
    }
}

// --- [TEXT]

fn duration(Estimate { value, low, high }: Estimate) -> String {
    let [value, low, high] = [Some(value), low, high].map(|bound| bound.map_or_default(|bound| elapsed(seconds(bound), Direction::Auto)));
    match (low, high) {
        (low, high) if low == high => value,
        (low, high) if high.is_empty() => format!("{low} or more"),
        (low, high) => format!("{value} ({low} to {high})"),
    }
}

fn seconds(value: f64) -> SignedDuration { SignedDuration::try_from_secs_f64(value).unwrap_or(SignedDuration::MAX) }
