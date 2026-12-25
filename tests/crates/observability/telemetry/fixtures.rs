use core::cell::OnceCell;
use core::error::Error;
use core::net::Ipv4Addr;
use std::io;

use axum::Router;
use jiff::{SignedDuration, Timestamp};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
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
use tokio::task::JoinSet;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::{resource_logs, resource_metrics, resource_spans};
use zirbana_telemetry::{Batch, TelemetryStore};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Failure = Box<dyn Error + Send + Sync>;

pub(crate) const SECOND: u64 = 1_000_000_000;

pub(crate) const INSTRUMENTS: [Instrument; 5] = [Instrument::Counter, Instrument::UpDownCounter, Instrument::Gauge, Instrument::Delta, Instrument::UpDownDelta];

pub(crate) fn history() -> io::Result<(TempDir, TelemetryStore)> {
    let folder = TempDir::new()?;
    let store = TelemetryStore::new(&folder.path().join("history.sqlite"));
    Ok((folder, store))
}

pub(crate) async fn emptied() -> Result<TelemetryStore, Failure> {
    thread_local! { static OPEN: OnceCell<(TempDir, TelemetryStore)> = const { OnceCell::new() } }
    let store = OPEN.with(|open| open.get_or_try_init(history).map(|(_, store)| store.clone()))?;
    store.expire(Timestamp::MAX).await?;
    Ok(store)
}

pub(crate) fn at(second: u64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second.cast_signed()) }

pub(crate) fn attributes(pairs: &[(&'static str, &str)]) -> Vec<opentelemetry_proto::tonic::common::v1::KeyValue> {
    Attributes::from(pairs.iter().map(|(key, value)| KeyValue::new(*key, (*value).to_owned()))).0
}

fn resource(pairs: &[(&'static str, &str)]) -> Vec<KeyValue> { pairs.iter().map(|(key, value)| KeyValue::new(*key, (*value).to_owned())).collect() }

pub(crate) fn metrics(described: &[(&'static str, &str)], held: Vec<Metric>) -> Batch {
    Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics(resource(described), held)] })
}

pub(crate) fn logs(described: &[(&'static str, &str)], held: Vec<LogRecord>) -> Batch { Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![resource_logs(resource(described), held)] }) }

pub(crate) fn traces(described: &[(&'static str, &str)], held: Vec<Span>) -> Batch { Batch::Traces(ExportTraceServiceRequest { resource_spans: vec![resource_spans(resource(described), held)] }) }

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
    let series = Series { time: at(1), start: None, name: "jobs", unit: "{job}", instrument: Instrument::Gauge };
    metrics(described, zirbana_telemetry::metrics::metrics([series.point(number(3), [])]))
}

pub(crate) async fn served(router: Router) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    Ok((endpoint, JoinSet::from_iter([axum::serve(listener, router).into_future()])))
}
