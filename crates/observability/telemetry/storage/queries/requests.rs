use core::{fmt, ops::Add};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, fmt::friendly::Direction};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE, MESSAGING_DESTINATION_NAME, MESSAGING_OPERATION_NAME, NETWORK_PROTOCOL_NAME, RPC_METHOD, RPC_SYSTEM_NAME, SERVER_ADDRESS,
};
use opentelemetry_semantic_conventions::metric::{HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Transaction;
use sqlx_sqlite::Sqlite;
use uuid::Uuid;

use super::errors::is_failed;
use super::series::{Increase, Measurement, Series, origin};
use super::{Filter, Page, Query, QueryKind, Scope, Selection, elapsed, field, list};
use crate::ServiceIdentity;
use crate::metrics::{Estimate, Histogram};
use crate::signals::attributes::{attribute, text};
use crate::storage::{StoreError, TelemetryStore};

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
        let service = &self.service;
        let origin = ServiceIdentity { deployment: None, ..service.clone() }.to_string();
        let route = [Some(&origin), Some(&self.kind), self.method.as_ref(), self.route.as_ref()].into_iter().flatten();
        let parts = [
            list(" ", route.cloned()),
            field("deployment", service.deployment.as_ref()),
            field("version", service.version.as_ref()),
            self.latency.map_or_else(|| "no measured requests".to_owned(), |latency| latency.to_string()),
            field("baseline", self.baseline),
            self.latency.zip(self.baseline).map_or_default(|(latency, baseline)| latency.change_since(baseline)),
        ];
        out.write_str(&list(" · ", parts))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Latency {
    pub requests: u64,
    pub failed: u64,
    pub unknown: u64,
    pub p50: Option<Estimate>,
    pub p95: Option<Estimate>,
    pub p99: Option<Estimate>,
}

impl Latency {
    #[expect(clippy::cast_precision_loss, reason = "Error rates are fractions of request counts")]
    #[must_use]
    pub fn error_rate(self) -> f64 { self.failed as f64 / self.requests.saturating_sub(self.unknown).max(1) as f64 }

    const fn percentiles(self) -> [(&'static str, Option<Estimate>); 3] { [("p50", self.p50), ("p95", self.p95), ("p99", self.p99)] }

    fn change_since(self, baseline: Self) -> String {
        let changes = self.percentiles().into_iter().zip(baseline.percentiles()).map(|((name, latest), (_, earlier))| {
            let change = latest.zip(earlier).map(|(latest, earlier)| elapsed(seconds(latest.value - earlier.value), Direction::ForceSign));
            format!("{name} {}", change.as_deref().unwrap_or("unknown"))
        });
        format!("change {}, error rate {:+.2} percentage points", changes.format(", "), 100.0 * (self.error_rate() - baseline.error_rate()))
    }
}

impl fmt::Display for Latency {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unknown = if self.unknown > 0 { format!(", {} unknown", self.unknown) } else { String::new() };
        let percentiles = self.percentiles().into_iter().filter_map(|(name, estimate)| Some(field(name, Some(duration(estimate?)))));
        out.write_str(&list(" · ", [format!("{} of {} requests failed{unknown}", self.failed, self.requests), percentiles.format(", ").to_string()]))
    }
}

// --- [REQUESTS]

#[derive(Clone, Copy)]
enum Outcome {
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Clone, Default)]
pub(super) struct Requests {
    pub(super) count: u64,
    pub(super) failed: u64,
    pub(super) unknown: u64,
    pub(super) successes: Histogram,
    pub(super) failures: Histogram,
}

impl Add for Requests {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        let Self { count, failed, unknown, successes, failures } = other;
        Self {
            count: self.count.saturating_add(count),
            failed: self.failed.saturating_add(failed),
            unknown: self.unknown.saturating_add(unknown),
            successes: self.successes + successes,
            failures: self.failures + failures,
        }
    }
}

impl Requests {
    fn latency(self) -> Option<Latency> {
        let Self { count: requests, failed, unknown, successes, failures } = self;
        let durations = successes + failures;
        let percentile = |share| durations.quantile(share).map(|estimate| Estimate { low: estimate.low.or(Some(0.0)), ..estimate });
        (requests > 0).then(|| Latency { requests, failed, unknown, p50: percentile(0.50), p95: percentile(0.95), p99: percentile(0.99) })
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Endpoint {
    service: ServiceIdentity,
    route: Option<String>,
    method: Option<String>,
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

// --- [MEASUREMENTS]

impl Series<Histogram> {
    fn attribute_value(&self, key: &str) -> Option<&Value> { self.attributes.get(key).or_else(|| self.resource.get(key)) }

    fn text(&self, key: &str) -> Option<&str> { self.attribute_value(key)?.as_str().filter(|value| !value.is_empty()) }

    pub(super) fn is_forwarded(&self) -> bool { self.name == HTTP_CLIENT_REQUEST_DURATION }

    fn outcome(&self) -> Outcome {
        let call = self.text("rpc.status_code").map(|status| SERVER_FAULTS.contains(&status));
        let answer = || self.attribute_value(HTTP_RESPONSE_STATUS_CODE).and_then(Value::as_u64).map(|status| status >= 500);
        match call.or_else(answer) {
            Some(true) => Outcome::Failed,
            None if self.text(RPC_SYSTEM_NAME).is_some() => Outcome::Unknown,
            Some(false) | None => Outcome::Succeeded,
        }
    }

    pub(super) fn requests(&self, from: Timestamp) -> impl Iterator<Item = (Timestamp, Increase<Requests>)> {
        let (outcome, is_session) = (self.outcome(), self.text(NETWORK_PROTOCOL_NAME).is_some_and(|protocol| SESSIONS.contains(&protocol)));
        self.increases(from).into_iter().map(move |(at, Increase { prior, begun, amount })| {
            let (count, durations) = (amount.count(), if is_session { Histogram::default() } else { amount });
            let amount = match outcome {
                Outcome::Succeeded => Requests { count, successes: durations, ..Requests::default() },
                Outcome::Failed => Requests { count, failed: count, failures: durations, ..Requests::default() },
                Outcome::Unknown => Requests { count, unknown: count, successes: durations, ..Requests::default() },
            };
            (at, Increase { prior, begun, amount })
        })
    }

    fn endpoint(&self, deployment: Option<&str>) -> Endpoint {
        let ServiceIdentity { namespace, environment, checkout, name, process, deployment: own, .. } = origin(&self.resource);
        let deployment = deployment.map(str::to_owned).or(own);
        let address = list("", [SERVER_ADDRESS, HTTP_ROUTE].map(|key| self.text(key).unwrap_or_default().to_owned()));
        let service = ServiceIdentity { namespace, environment, checkout, name, process, deployment, ..ServiceIdentity::default() };
        Endpoint { service, route: Some(address).filter(|address| !address.is_empty()), method: self.text(HTTP_REQUEST_METHOD).map(str::to_owned) }
    }
}

impl Selection<'_> {
    pub(super) async fn request_series(&self, snapshot: &mut Transaction<'static, Sqlite>) -> Result<Vec<Series<Histogram>>, StoreError> {
        let metrics = [HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION];
        let (mut series, _) = self.series(snapshot, &metrics, usize::MAX, |point| point.distribution().into_iter().collect()).await?;
        series.retain(|series| !series.is_forwarded() || self.deployment.is_some() && series.text(HTTP_ROUTE).is_some());
        for siblings in series.chunk_by_mut(|left, right| left.name == right.name && left.resource == right.resource) {
            let readings = siblings.iter().flat_map(|series| &series.measurements).map(|(at, measurement)| (*at, measurement.receipt)).collect::<BTreeMap<_, _>>();
            for series in siblings {
                let appeared = series.measurements.first_key_value().map(|(at, _)| *at);
                let before = appeared.and_then(|appeared| readings.range(..appeared).next_back());
                series.measurements.extend(before.map(|(at, receipt)| (*at, Measurement { receipt: *receipt, start: None, value: Some(Histogram::default()) })));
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

impl Filter for ServiceFilter {
    type Record = RouteStatistics;

    const KIND: QueryKind = QueryKind::Services;

    async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let Self { trace, baseline } = &query.filter;
        let (mut snapshot, selection) = store.select(query, now, Scope { after: query.after, trace: *trace, baseline: baseline.as_deref(), .. }).await?;
        selection.page_of_rows(&sqlx::query(include_str!("services.sql")).bind(selection.parameters(&query.filter)?).fetch_all(&mut *snapshot).await?)
    }
}

impl Filter for RouteFilter {
    type Record = RouteStatistics;

    const KIND: QueryKind = QueryKind::Routes;

    async fn read(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<RouteStatistics>, StoreError> {
        let (baseline, arrivals) = (query.filter.baseline.as_deref(), query.after.unwrap_or_default());
        let (mut snapshot, selection) = store.select(query, now, Scope { baseline, .. }).await?;
        let series = selection.request_series(&mut snapshot).await?;
        let measured = series.iter().map(|series| {
            let requests = series.requests(selection.since.into()).map(|(_, increase)| increase.amount).reduce(Add::add).unwrap_or_default();
            (series.endpoint(selection.deployment), (origin(&series.resource).deployment, series.latest_batch(), requests))
        });
        let arrived = measured.into_group_map().into_iter().filter(|(_, parts)| parts.iter().any(|(_, batch, _)| *batch > arrivals));
        let records = arrived.sorted_by(|(left, _), (right, _)| left.cmp(right)).map(|(Endpoint { service, route, method }, parts)| {
            let latency =
                |release: Option<&str>| parts.iter().filter(|(deployment, ..)| deployment.as_deref() == release).map(|(.., requests)| requests.clone()).reduce(Add::add).and_then(Requests::latency);
            let (latency, baseline) = (latency(service.deployment.as_deref()), baseline.and_then(|baseline| latency(Some(baseline))));
            RouteStatistics { service, kind: "http".to_owned(), route, method, latency, baseline }
        });
        let (records, limit) = (records.collect_vec(), query.limit().get() as usize);
        let total = records.len() as u64;
        Ok(selection.page(records.into_iter().take(limit).collect(), total))
    }
}
