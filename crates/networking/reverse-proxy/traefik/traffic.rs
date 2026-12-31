use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::sync::Arc;

use heck::ToShoutySnakeCase;
use http::StatusCode;
use itertools::{Itertools, chain};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::common::v1;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Histogram, HistogramDataPoint, Metric, metric::Data};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, NETWORK_PROTOCOL_NAME, RPC_RESPONSE_STATUS_CODE, RPC_SYSTEM_NAME};
use opentelemetry_semantic_conventions::metric::{HTTP_CLIENT_REQUEST_DURATION, HTTP_SERVER_REQUEST_DURATION};
use tokio::task::spawn_blocking;
use tonic::Code;
use zirbana_telemetry::metrics::{Instrument, Observation, Point, metrics, number, points};
use zirbana_telemetry::prometheus::{Exposition, FamilyError, Scrape, Target};
use zirbana_telemetry::signals::{text, unix_nanos};

use super::configuration::owner;
use super::{Host, Proxy, RouteError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Outcome {
    Http(StatusCode),
    Grpc(Option<Code>),
}

impl Outcome {
    fn read(labels: &[v1::KeyValue]) -> Option<Self> {
        let code = text(labels, "code")?.as_bytes();
        match text(labels, "protocol") {
            Some("grpc" | "grpc-web") => Some(Self::Grpc(Some(Code::from_bytes(code)).filter(|code| *code != Code::Unknown))),
            _ => StatusCode::from_bytes(code).ok().map(Self::Http),
        }
    }

    fn is_server_error(self) -> bool {
        match self {
            Self::Http(status) => status.is_server_error(),
            Self::Grpc(code) => matches!(code, Some(Code::DeadlineExceeded | Code::Unimplemented | Code::Internal | Code::Unavailable | Code::DataLoss)),
        }
    }

    fn is_error(self) -> bool { self.is_server_error() || matches!(self, Self::Http(status) if status.is_client_error()) }

    fn attributes(self, is_error: fn(Self) -> bool) -> impl Iterator<Item = KeyValue> {
        let (system, status) = match self {
            Self::Http(status) => (None, Some(KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(status.as_u16())))),
            Self::Grpc(code) => (Some(KeyValue::new(RPC_SYSTEM_NAME, "grpc")), code.map(|code| KeyValue::new(RPC_RESPONSE_STATUS_CODE, format!("{code:?}").to_shouty_snake_case()))),
        };
        let error = status.as_ref().filter(|_| is_error(self)).map(|status| KeyValue::new(ERROR_TYPE, status.value.to_string()));
        chain!(system, status, error)
    }
}

#[derive(Debug)]
pub struct Traffic {
    pub failures: Vec<Arc<TrafficError>>,
    pub connections: BTreeMap<String, u64>,
    at: Timestamp,
    started: Option<Timestamp>,
    routes: BTreeMap<String, Vec<HistogramDataPoint>>,
    services: BTreeMap<String, Vec<HistogramDataPoint>>,
}

#[derive(Debug, thiserror::Error)]
pub enum TrafficError {
    #[error("Traefik does not report when it started")]
    Start,
    #[error(transparent)]
    Family(#[from] FamilyError),
}

impl TrafficError {
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Start => ErrorKind::Other,
            Self::Family(_) => ErrorKind::InvalidData,
        }
    }
}

impl Traffic {
    pub fn read(exposition: &[u8], at: Timestamp) -> Self {
        let Scrape { batch, errors } = Exposition::guessed(exposition).parse(exposition, at, &Target::default());
        let named = |name| batch.metrics().map(|(_, metric)| metric).filter(move |metric| metric.name == name);
        let started = named("process_start_time_seconds").flat_map(points).flat_map(Point::readings).find_map(|reading| {
            let since = SignedDuration::try_from_secs_f64(reading.value?).ok()?;
            Timestamp::UNIX_EPOCH.checked_add(since).ok()
        });
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "Traefik counts whole connections")]
        let connections =
            named("traefik_open_connections").flat_map(points).flat_map(Point::readings).filter_map(|reading| Some((text(reading.point.attributes, "entrypoint")?.to_owned(), reading.value? as u64)));
        let durations = |family| {
            let histograms = named(family).filter_map(|metric| match &metric.data {
                Some(Data::Histogram(histogram)) => Some(&histogram.data_points),
                _ => None,
            });
            histograms.flatten()
        };
        let own = |point: &HistogramDataPoint, label| Some(text(&point.attributes, label)?.strip_suffix("@file")?.to_owned());
        let routes = durations("traefik_router_request_duration_seconds").filter_map(|point| Some((owner(&own(point, "router")?).to_owned(), attributed(point, Outcome::is_server_error, None))));
        let services = durations("traefik_service_request_duration_seconds").filter_map(|point| {
            let service = own(point, "service")?;
            let requests = attributed(point, Outcome::is_error, Some(&service));
            Some((service, requests))
        });
        let [routes, services] = [routes.into_group_map(), services.into_group_map()].map(|requests| requests.into_iter().collect());
        let failures = errors.into_iter().map(TrafficError::Family).chain(started.is_none().then_some(TrafficError::Start)).map(Arc::new).collect();
        Self { failures, connections: connections.into_grouping_map().sum().into_iter().collect(), at, started, routes, services }
    }

    pub fn revisions(&self, route: &str) -> BTreeSet<&str> { self.services.keys().filter(|service| owner(service) == route).filter_map(|service| revision(service)).collect() }

    pub fn route(&self, route: &str) -> Vec<Metric> {
        let requests = match self.routes.get(route) {
            Some(requests) => requests.as_slice(),
            None if self.failures.is_empty() => &[],
            None => return Vec::new(),
        };
        let count = |name, requests: u64| (name, "{request}", Instrument::Counter, Some(number(requests)));
        let failed = requests.iter().filter(|point| text(&point.attributes, ERROR_TYPE).is_some());
        let counts = [count("route.requests", requests.iter().map(|point| point.count).sum()), count("route.errors", failed.map(|point| point.count).sum())];
        metrics(Observation { time: self.at, start: self.started }.points([], counts)).into_iter().chain(self.durations(HTTP_SERVER_REQUEST_DURATION, None, requests)).collect()
    }

    pub fn revision(&self, route: &str, label: &str, since: Option<Timestamp>) -> Option<Metric> {
        let own = self.services.iter().filter(|(service, _)| owner(service) == route && revision(service) == Some(label));
        self.durations(HTTP_CLIENT_REQUEST_DURATION, since, own.flat_map(|(_, requests)| requests))
    }

    fn durations<'traffic>(&self, name: &str, since: Option<Timestamp>, requests: impl IntoIterator<Item = &'traffic HistogramDataPoint>) -> Option<Metric> {
        let start = self.started.max(since).filter(|start| *start <= self.at).map_or_default(unix_nanos);
        let points = requests.into_iter().map(|point| HistogramDataPoint { start_time_unix_nano: point.start_time_unix_nano.max(start), ..point.clone() });
        let data_points = points.collect::<Vec<_>>();
        (!data_points.is_empty()).then(|| {
            let histogram = Histogram { aggregation_temporality: AggregationTemporality::Cumulative.into(), data_points };
            Metric { name: name.to_owned(), unit: "s".to_owned(), data: Some(Data::Histogram(histogram)), ..Metric::default() }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn revision(service: &str) -> Option<&str> { service.splitn(3, '/').nth(2) }

fn attributed(point: &HistogramDataPoint, is_error: fn(Outcome) -> bool, service: Option<&str>) -> HistogramDataPoint {
    let label = |name| text(&point.attributes, name);
    let method = label("method").map(|method| match method {
        "EXTENSION_METHOD" | "NON_UTF8_HTTP_METHOD" => "_OTHER",
        known => known,
    });
    let named = [(HTTP_REQUEST_METHOD, method), (NETWORK_PROTOCOL_NAME, label("protocol")), ("traefik.service", service)];
    let named = named.into_iter().filter_map(|(key, value)| Some(KeyValue::new(key, value?.to_owned())));
    let outcome = Outcome::read(&point.attributes).into_iter().flat_map(|outcome| outcome.attributes(is_error));
    HistogramDataPoint { attributes: Attributes::from(named.chain(outcome)).0, ..point.clone() }
}

impl<H: Host> Proxy<H> {
    pub async fn traffic(&self) -> Result<Traffic, RouteError> {
        let exposition = self.host.get(&format!("http://{}/metrics", self.administration.address())).await?;
        let at = Timestamp::now();
        Ok(spawn_blocking(move || Traffic::read(&exposition, at)).await.map_err(io::Error::from)?)
    }
}
