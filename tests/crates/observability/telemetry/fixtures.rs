use core::{cell::OnceCell, error::Error, net::Ipv4Addr, time::Duration};
use std::io;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_proto::tonic::trace::v1::{Span, Status};
use opentelemetry_proto::transform::common::tonic::Attributes;
use tempfile::TempDir;
use tokio::net::TcpListener;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::metrics::{Instrument, Observation, number};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::{resource_logs, resource_metrics, resource_spans};
use zirbana_telemetry::storage::{Forwarding, Page, Query};
use zirbana_telemetry::{Acceptance, Batch, OtlpExporter, Protocol, TelemetryServer, TelemetryStore};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROTOBUF: &str = "application/x-protobuf";
pub(crate) const ACCEPTED: Acceptance = Acceptance { store: None, rejected: 0, message: None };
pub(crate) const SECOND: u64 = 1_000_000_000;
pub(crate) const RECEIVERS: [&str; 2] = ["collector", "archive"];

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Failure = Box<dyn Error + Send + Sync>;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn temporary_store() -> io::Result<(TempDir, TelemetryStore)> {
    let folder = cfg_select! {
        target_os = "linux" => TempDir::new_in("/dev/shm"),
        _ => TempDir::new(),
    }?;
    let store = TelemetryStore::new(&folder.path().join("history.sqlite"));
    Ok((folder, store))
}

pub(crate) async fn empty_store() -> Result<TelemetryStore, Failure> {
    thread_local! { static OPEN: OnceCell<(TempDir, TelemetryStore)> = const { OnceCell::new() } }
    let store = OPEN.with(|open| open.get_or_try_init(temporary_store).map(|(_, store)| store.clone()))?;
    for destination in RECEIVERS {
        store.abandon(destination, Timestamp::MAX).await?;
    }
    Ok(store)
}

pub(crate) fn destinations(endpoint: &str, protocol: Protocol) -> Result<Destinations, Failure> { Ok(Destination { endpoint: endpoint.parse()?, protocol: Some(protocol) }.into()) }

pub(crate) fn exporter(endpoint: &str, protocol: Protocol, variables: &[(&str, &str)]) -> Result<OtlpExporter, Failure> {
    Ok(OtlpExporter::new(&destinations(endpoint, protocol)?, variables.iter().map(|(name, value)| (name.into(), value.into())))?)
}

pub(crate) fn replica(endpoint: &str) -> Result<OtlpExporter, Failure> { Ok(OtlpExporter::new(&Destinations::of_store(endpoint.parse()?), [])?) }

pub(crate) fn server(store: &TelemetryStore, limits: Limits, destinations: impl IntoIterator<Item = (String, OtlpExporter)>) -> TelemetryServer {
    TelemetryServer::new(store.clone(), limits, Forwarding { destinations: destinations.into_iter().collect(), interval: Duration::from_millis(10), .. })
}

pub(crate) async fn listening() -> io::Result<(TcpListener, String)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    Ok((listener, endpoint))
}

pub(crate) fn only<R>(page: Page<R>) -> Result<R, Failure> { page.records.into_iter().exactly_one().map_err(|rest| format!("{} records in place of one", rest.count()).into()) }
pub(crate) fn everything<F>(filter: F) -> Query<F> { Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::from(filter) } }
pub(crate) fn at(second: u64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second.cast_signed()) }

pub(crate) fn attributes(pairs: &[(&'static str, &str)]) -> Vec<opentelemetry_proto::tonic::common::v1::KeyValue> { Attributes::from(resource_attributes(pairs)).0 }
pub(crate) fn metrics(labels: &[(&'static str, &str)], records: Vec<Metric>) -> Batch { resource_metrics(resource_attributes(labels), records).into() }
pub(crate) fn logs(labels: &[(&'static str, &str)], records: Vec<LogRecord>) -> Batch { resource_logs(resource_attributes(labels), records).into() }
pub(crate) fn traces(labels: &[(&'static str, &str)], records: Vec<Span>) -> Batch { resource_spans(resource_attributes(labels), records).into() }

pub(crate) fn line(second: u64, text: &str) -> LogRecord {
    LogRecord { time_unix_nano: second * SECOND, body: Some(AnyValue { value: Some(Value::StringValue(text.to_owned())) }), ..LogRecord::default() }
}

pub(crate) fn request(id: u64, route: &str, millis: u64, is_failed: bool) -> Span {
    Span {
        trace_id: u128::from(id + 1).to_be_bytes().into(),
        span_id: (id + 1).to_be_bytes().into(),
        name: format!("GET {route}"),
        kind: SpanKind::Server.into(),
        start_time_unix_nano: SECOND,
        end_time_unix_nano: SECOND + millis * 1_000_000,
        attributes: attributes(&[("http.request.method", "GET"), ("http.route", route)]),
        status: is_failed.then(|| Status { message: String::new(), code: StatusCode::Error.into() }),
        ..Span::default()
    }
}

pub(crate) fn gauge(described: &[(&'static str, &str)]) -> Batch {
    let points = Observation { time: at(1), start: None }.points([], [("jobs", "{job}", Instrument::Gauge, Some(number(3)))]);
    metrics(described, zirbana_telemetry::metrics::metrics(points))
}

fn resource_attributes(pairs: &[(&'static str, &str)]) -> impl Iterator<Item = KeyValue> { pairs.iter().map(|(key, value)| KeyValue::new(*key, (*value).to_owned())) }
