use core::{fmt, ops::Add};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, NETWORK_PROTOCOL_NAME, RPC_METHOD, RPC_RESPONSE_STATUS_CODE, RPC_SYSTEM_NAME,
    SERVER_ADDRESS,
};
use opentelemetry_semantic_conventions::metric::{HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Transaction, types::Json};
use sqlx_sqlite::Sqlite;
use uuid::Uuid;

use super::errors::{is_failed, nonempty};
use super::series::{Increase, Measurement, StoredSeries, origin};
use super::{Filter, Line, Page, Query, Selection, elapsed};
use crate::signals::attributes::{attribute, text};
use crate::storage::{StoreError, TelemetryStore};
use crate::{Estimate, Histogram, Outcomes, ServiceIdentity, Traffic};

// --- [VALUES] --------------------------------------------------------------------------

const SESSIONS: [&str; 2] = ["websocket", "sse"];
const SERVER_FAULTS: [&str; 6] = ["UNKNOWN", "DEADLINE_EXCEEDED", "UNIMPLEMENTED", "INTERNAL", "UNAVAILABLE", "DATA_LOSS"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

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
}

impl fmt::Display for RouteStatistics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ServiceIdentity { deployment, version, .. } = &self.service;
        Line::new(out)
            .with([ServiceIdentity { deployment: None, ..self.service.clone() }])
            .with([[Some(&self.kind), self.method.as_ref(), self.route.as_ref()].into_iter().flatten().join(" ")])
            .field("deployment", deployment.as_ref())
            .field("version", version.as_ref())
            .with([self.latency.map_or_else(|| "no measured requests".to_owned(), |latency| latency.to_string())])
            .field("baseline", self.baseline)
            .with(self.latency.zip(self.baseline).map(|(latency, baseline)| latency.change_since(baseline)))
            .end()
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
    fn new(Traffic { outcomes, latencies }: Traffic) -> Option<Self> {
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
        let percentiles = self.percentiles().into_iter().filter_map(|(name, estimate)| Some(format!("{name} {}", duration(estimate?))));
        Line::new(out).with([self.outcomes]).with([percentiles.format(", ")]).end()
    }
}

// --- [REQUESTS]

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

// --- [MEASUREMENTS]

impl StoredSeries<BTreeMap<Timestamp, Measurement<Histogram>>> {
    fn attribute_value(&self, key: &str) -> Option<&Value> { self.attributes.get(key).or_else(|| self.resource.get(key)) }

    fn text(&self, key: &str) -> Option<&str> { self.attribute_value(key)?.as_str().filter(|value| !value.is_empty()) }

    pub(super) fn is_forwarded(&self) -> bool { self.name == HTTP_CLIENT_REQUEST_DURATION }

    fn judgement(&self) -> fn(u64) -> Outcomes {
        let call = self.text(RPC_RESPONSE_STATUS_CODE).map(|status| SERVER_FAULTS.contains(&status));
        let answer = || self.attribute_value(HTTP_RESPONSE_STATUS_CODE).and_then(Value::as_u64).map(|status| status >= 500);
        match call.or_else(answer) {
            Some(true) => |failed| Outcomes { failed, .. },
            None if self.text(RPC_SYSTEM_NAME).is_some() => |unknown| Outcomes { unknown, .. },
            Some(false) | None => |succeeded| Outcomes { succeeded, .. },
        }
    }

    pub(super) fn requests(&self, from: Timestamp) -> impl Iterator<Item = (Timestamp, Increase<Traffic>)> {
        let (judged, is_session) = (self.judgement(), self.text(NETWORK_PROTOCOL_NAME).is_some_and(|protocol| SESSIONS.contains(&protocol)));
        self.increases(from, Histogram::growth).into_iter().map(move |(at, increase)| {
            let amount = Traffic { outcomes: judged(increase.amount.count()), latencies: if is_session { Histogram::default() } else { increase.amount } };
            (at, Increase { amount, ..increase })
        })
    }

    fn endpoint(&self, deployment: Option<&str>) -> (ServiceIdentity, Option<String>, Option<String>) {
        let service = origin(&self.resource).program();
        let service = ServiceIdentity { deployment: deployment.map(str::to_owned).or(service.deployment), ..service };
        let address = [SERVER_ADDRESS, HTTP_ROUTE].map(|key| self.text(key).unwrap_or_default()).concat();
        (service, nonempty(&address), self.text(HTTP_REQUEST_METHOD).map(str::to_owned))
    }
}

impl<F: Filter> Selection<'_, F> {
    pub(super) async fn request_series(&self, snapshot: &mut Transaction<'static, Sqlite>) -> Result<Vec<StoredSeries<BTreeMap<Timestamp, Measurement<Histogram>>>>, StoreError> {
        let metrics = [HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION];
        let (mut series, _) = self.series(snapshot, &metrics, usize::MAX, |point| point.distribution().into_iter().collect()).await?;
        series.retain(|series| !series.is_forwarded() || self.deployment.is_some() && series.text(HTTP_ROUTE).is_some());
        for siblings in series.chunk_by_mut(|left, right| left.name == right.name && left.resource == right.resource) {
            let readings = siblings.iter().flat_map(|series| &series.samples).map(|(at, measurement)| (*at, measurement.receipt)).collect::<BTreeMap<_, _>>();
            for series in siblings {
                let appeared = series.samples.first_key_value().map(|(at, _)| *at);
                let before = appeared.and_then(|appeared| readings.range(..appeared).next_back());
                series.samples.extend(before.map(|(at, receipt)| (*at, Measurement { receipt: *receipt, start: None, value: Some(Histogram::default()) })));
            }
        }
        Ok(series)
    }
}

// --- [TEXT]

pub(super) fn duration(Estimate { value, low, high }: Estimate) -> String {
    let [value, low, high] = [Some(value), low, high].map(|bound| bound.map_or_default(|bound| elapsed(seconds(bound), Direction::Auto)));
    match (low, high) {
        (low, high) if low == high => value,
        (low, high) if high.is_empty() => format!("{low} or more"),
        (low, high) => format!("{value} ({low} to {high})"),
    }
}

fn seconds(value: f64) -> SignedDuration { SignedDuration::try_from_secs_f64(value).unwrap_or(SignedDuration::MAX) }

// --- [QUERIES]

impl ServiceFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, query.after).await?;
        selection.page_of_rows(&sqlx::query(include_str!("services.sql")).bind(Json(&selection)).fetch_all(&mut *snapshot).await?)
    }
}

impl RouteFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let (baseline, arrivals) = (query.filter.baseline.as_deref(), query.after.unwrap_or_default());
        let (mut snapshot, selection) = store.select(query, now, None).await?;
        let series = selection.request_series(&mut snapshot).await?;
        let measured = series.iter().map(|series| {
            let requests = series.requests(selection.since.into()).map(|(_, increase)| increase.amount).reduce(Add::add).unwrap_or_default();
            (series.endpoint(selection.deployment), (origin(&series.resource).deployment, series.latest_batch(), requests))
        });
        let arrived = measured.into_group_map().into_iter().filter(|(_, parts)| parts.iter().any(|(_, batch, _)| *batch > arrivals));
        let records = arrived.sorted_by(|(left, _), (right, _)| left.cmp(right)).map(|((service, route, method), parts)| {
            let latency =
                |release: Option<&str>| parts.iter().filter(|(deployment, ..)| deployment.as_deref() == release).map(|(.., requests)| requests.clone()).reduce(Add::add).and_then(Latency::new);
            let (latency, baseline) = (latency(service.deployment.as_deref()), baseline.and_then(|baseline| latency(Some(baseline))));
            RouteStatistics { service, kind: "http".to_owned(), route, method, latency, baseline }
        });
        Ok(selection.page(records.collect(), 0))
    }
}
