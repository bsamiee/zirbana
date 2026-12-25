use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_ENCODING, CONTENT_TYPE};
use axum::middleware::map_request_with_state;
use futures::future::join_all;
use futures::{FutureExt, StreamExt, stream};
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::NumberDataPoint;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::Span;
use proptest::collection::vec;
use proptest::property_test;
use proptest::sample::select;
use prost::Message;
use reqwest::{Body, Client};
use rstest::rstest;
use serde::Deserialize;
use serde_json::Deserializer;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use strum::VariantArray;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use zirbana_faults::ran;
use zirbana_faults::wire::served;
use zirbana_telemetry::export::{Delivery, Destination, Destinations, Disposition};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::prometheus::scrape;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::text;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, Protocol, Signal, TelemetryStore};

use crate::fixtures::{Failure, at, attributes, emptied, gauge, history, line, logs, metrics, request, traces};

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMIT: NonZero<u32> = NonZero::new(4096).unwrap();
const PROTOBUF: &str = "application/x-protobuf";
const TORN: &str = "caf~~";

const fn limits() -> Limits { Limits { body_bytes: LIMIT, requests: NonZero::<u16>::MIN, timeout: Duration::from_secs(8), delivery_interval: Duration::from_millis(10) } }

async fn receiving(limits: Limits) -> Result<(TempDir, TelemetryStore, String, JoinSet<io::Result<()>>), Failure> {
    let (folder, store) = history()?;
    let (endpoint, serving) = served(OtlpReceiver::new(store.clone(), limits, []).router()).await?;
    Ok((folder, store, endpoint, serving))
}

fn exporter(endpoint: &str, protocol: Protocol, variable: (&str, &str)) -> Result<OtlpExporter, Failure> {
    let destinations = Destinations::from(Destination { endpoint: endpoint.parse()?, protocol: Some(protocol) });
    Ok(OtlpExporter::new(&destinations, [(variable.0.into(), variable.1.into())])?)
}

async fn held(store: &TelemetryStore) -> Result<Vec<String>, Failure> {
    let page = store.batches(&Query { since: Some(at(0)), ..Query::default() }, jiff::Timestamp::now()).await?;
    Ok(page.records.iter().rev().map(|held| format!("{:?}", held.batch)).collect())
}

// --- [DAMAGE]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Whole,
    Torn,
    Unreadable,
}

fn batch(signal: Signal, service: &str, torn: &str, records: &[(u64, Content)]) -> Batch {
    let described = |content: Content| {
        let double = |key: &str, number| KeyValue { key: key.to_owned(), value: Some(AnyValue { value: Some(any_value::Value::DoubleValue(number)) }), ..KeyValue::default() };
        let text = attributes(&[("text", if content == Content::Torn { torn } else { "whole" })]);
        let odd = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY].map(|number| double("odd", number));
        text.into_iter().chain(odd).chain((content == Content::Unreadable).then(|| double("ratio", 7.5))).collect()
    };
    let resource = [("service.name", service)];
    match signal {
        Signal::Logs => logs(&resource, records.iter().map(|&(second, content)| LogRecord { attributes: described(content), ..line(second, "declined") }).collect()),
        Signal::Traces => traces(&resource, records.iter().map(|&(id, content)| Span { attributes: described(content), ..request(id, "/pay", 5, false) }).collect()),
        Signal::Metrics => {
            let point = |&(second, content): &(u64, Content)| {
                let (series, point) = Series { time: at(second), start: None, name: "jobs", unit: "{job}", instrument: Instrument::Gauge }.point(number(second), []);
                (series, NumberDataPoint { attributes: described(content), ..point })
            };
            metrics(&resource, zirbana_telemetry::metrics::metrics(records.iter().map(point)))
        }
    }
}

fn damaged(protocol: Protocol, body: &[u8]) -> Vec<u8> {
    let (torn, ratio, unreadable) = match protocol {
        Protocol::HttpJson => (r"caf\ud83d~", "7.5", r#""7,5""#),
        Protocol::Grpc | Protocol::HttpProtobuf => ("caf\u{ff}~", "\u{21}\0\0\0\0\0\0\u{1e}\u{40}", "\u{27}\0\0\0\0\0\0\u{1e}\u{40}"),
    };
    let text = body.iter().map(|byte| char::from(*byte)).collect::<String>();
    text.replacen(TORN, "caf\u{ff}~", 1).replace(TORN, torn).replace(ratio, unreadable).chars().filter_map(|byte| u8::try_from(byte).ok()).collect()
}

async fn damaging(State(protocol): State<Protocol>, request: Request) -> Result<Request, StatusCode> {
    let (head, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(Request::from_parts(head, damaged(protocol, &body).into()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_batch_is_stored_without_the_records_nobody_can_read_and_its_sender_hears_of_them(
    #[strategy = select(Signal::VARIANTS)] signal: Signal,
    #[strategy = select(Protocol::VARIANTS)] protocol: Protocol,
    #[strategy = select(vec!["none", "gzip"])] compression: &'static str,
    #[strategy = select(vec!["shop", TORN])] service: &'static str,
    #[strategy = vec(select(vec![Content::Whole, Content::Torn, Content::Unreadable]), 1..6)] contents: Vec<Content>,
) {
    ran(async {
        let records = (1..).zip(contents).collect::<Vec<_>>();
        let (readable, unreadable) = records.iter().copied().partition::<Vec<_>, _>(|(_, content)| *content != Content::Unreadable);
        let is_sound = service != TORN && records.iter().all(|(_, content)| *content == Content::Whole);
        let store = emptied().await?;
        let router = OtlpReceiver::new(store.clone(), Limits::default(), []).router().layer(map_request_with_state(protocol, damaging));
        let (endpoint, _serving) = served(router).await?;
        let exporter = exporter(&endpoint, protocol, ("OTEL_EXPORTER_OTLP_COMPRESSION", if is_sound { compression } else { "none" }))?;
        let reported = match exporter.send(&batch(signal, service, TORN, &records)).await? {
            Delivery::Accepted { warning } => (0, warning.is_some()),
            Delivery::Rejected { records: rejected, reason } => (rejected, !reason.is_empty()),
        };
        assert_eq!(reported, (unreadable.len() as u64, !is_sound));
        let repaired = "caf\u{FFFD}~";
        let stored = batch(signal, if service == TORN { repaired } else { service }, repaired, &readable);
        assert_eq!(held(&store).await?, if readable.is_empty() { Vec::new() } else { vec![format!("{stored:?}")] });
        Ok(())
    })?;
}

#[rstest]
#[case::bytes_of_no_message(PROTOBUF, "identity", vec![0x0F], StatusCode::BAD_REQUEST)]
#[case::text_after_the_message("application/json", "identity", b"{} {}".to_vec(), StatusCode::BAD_REQUEST)]
#[case::media_type("text/plain", "identity", Vec::new(), StatusCode::UNSUPPORTED_MEDIA_TYPE)]
#[case::encoding(PROTOBUF, "br", Vec::new(), StatusCode::UNSUPPORTED_MEDIA_TYPE)]
#[tokio::test]
async fn a_refused_body_stores_nothing_and_answers_in_the_type_of_its_request(#[case] media: &str, #[case] encoding: &str, #[case] body: Vec<u8>, #[case] expected: StatusCode) -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = receiving(limits()).await?;
    let answer = Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, media).header(CONTENT_ENCODING, encoding).body(body).send().await?;
    let stated = if media == "application/json" { media } else { PROTOBUF };
    assert_eq!((answer.status(), answer.headers()[CONTENT_TYPE].to_str()?), (expected, stated));
    let refusal = answer.bytes().await?;
    let described = if media == "application/json" {
        serde_json::Value::deserialize(&mut Deserializer::from_slice(&refusal))?.get("details").and_then(serde_json::Value::as_array).map_or(0, Vec::len)
    } else {
        tonic_types::Status::decode(refusal)?.details.len()
    };
    assert_eq!(described, usize::from(expected == StatusCode::BAD_REQUEST), "bad data alone is described");
    assert_eq!(held(&store).await?, [""; 0]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_batch_over_the_limit_is_refused_for_good_however_it_is_packed(
    #[values(Protocol::Grpc, Protocol::HttpProtobuf, Protocol::HttpJson)] protocol: Protocol,
    #[values("none", "gzip")] compression: &str,
) -> Result<(), Failure> {
    let (_folder, _store, endpoint, _serving) = receiving(limits()).await?;
    let batch = logs(&[], vec![line(1, &"x".repeat(LIMIT.get() as usize))]);
    let refused = exporter(&endpoint, protocol, ("OTEL_EXPORTER_OTLP_COMPRESSION", compression))?.send(&batch).await;
    core::assert_matches!(refused, Err(failure) if matches!(failure.disposition(), Disposition::Refused));
    Ok(())
}

#[tokio::test]
async fn a_sender_is_asked_to_retry_what_is_not_stored_and_others_wait_for_their_turn() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let body = logs(&[], vec![line(1, "declined")]).encode(Protocol::HttpProtobuf)?;
    let ask = async |endpoint: &str, sent: Body| Ok::<_, Failure>(Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(sent).send().await?.status());

    let (stuck, _stuck) = served(OtlpReceiver::new(TelemetryStore::new(folder.path()), limits(), []).router()).await?;
    assert_eq!(ask(&stuck, body.clone().into()).await?, StatusCode::SERVICE_UNAVAILABLE, "the history is a folder");

    let brief = Limits { timeout: Duration::from_millis(300), ..limits() };
    let (slow, _slow) = served(OtlpReceiver::new(store.clone(), brief, []).router()).await?;
    let first = body.iter().take(1).copied().collect::<Vec<_>>();
    let endless = Body::wrap_stream(stream::once(async { Ok::<_, !>(first) }).chain(stream::pending()));
    assert_eq!(ask(&slow, endless).await?, StatusCode::SERVICE_UNAVAILABLE, "the rest of the batch never came");

    let (busy, _busy) = served(OtlpReceiver::new(store.clone(), limits(), []).router()).await?;
    for answer in join_all([(); 8].map(|()| ask(&busy, body.clone().into()))).await {
        assert_eq!(answer?, StatusCode::OK, "one request is in work, and the others wait");
    }
    assert_eq!(held(&store).await?.len(), 8);
    Ok(())
}

#[tokio::test]
async fn exports_that_wait_leave_their_connection_to_the_one_in_work() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let limits = Limits { body_bytes: Limits::default().body_bytes, ..limits() };
    let _serving = JoinSet::from_iter([OtlpReceiver::new(store, limits, []).serve(listener, pending())]);
    let exporter = exporter(&endpoint, Protocol::Grpc, ("OTEL_EXPORTER_OTLP_TIMEOUT", "7000"))?;
    let batch = logs(&[], vec![line(1, &"declined ".repeat(200_000))]);
    for sent in join_all([(); 4].map(|()| exporter.send(&batch))).await {
        assert_eq!(sent?, Delivery::Accepted { warning: None });
    }
    Ok(())
}

#[tokio::test]
async fn a_batch_that_arrived_is_stored_though_its_sender_left_and_the_receiver_stops() -> Result<(), Failure> {
    let (folder, store) = history()?;
    store.expire(at(1)).await?;
    let mut writer = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::raw_sql("BEGIN IMMEDIATE").execute(&mut writer).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}/v1/logs", listener.local_addr()?);
    let (stop, stopped) = oneshot::channel::<()>();
    let mut serving = JoinSet::from_iter([OtlpReceiver::new(store.clone(), limits(), []).serve(listener, stopped.map(drop))]);
    let sent = logs(&[], vec![line(1, "declined")]);
    let request = Client::new().post(endpoint).timeout(Duration::from_secs(1)).header(CONTENT_TYPE, PROTOBUF).body(sent.encode(Protocol::HttpProtobuf)?);
    assert!(request.send().await.is_err_and(|left| left.is_timeout()), "another writer holds the history");
    stop.send(()).map_err(|()| "the receiver stopped by itself")?;
    sqlx::raw_sql("COMMIT").execute(&mut writer).await?;
    serving.join_next().await.ok_or("the receiver was never started")???;
    assert_eq!(held(&store).await?, [format!("{sent:?}")]);
    Ok(())
}

#[tokio::test]
async fn a_receiver_passes_on_what_it_stores_and_what_an_earlier_run_left() -> Result<(), Failure> {
    let ((_near, store), (_far, collected)) = (history()?, history()?);
    let [left, sent] = ["left", "sent"].map(|text| logs(&[], vec![line(1, text)]));
    store.record(&left, at(9), None, &["collector"]).await?;
    let (collector, _collecting) = served(OtlpReceiver::new(collected.clone(), limits(), []).router()).await?;
    let plain = ("OTEL_EXPORTER_OTLP_COMPRESSION", "none");
    let destination = ("collector".to_owned(), exporter(&collector, Protocol::HttpProtobuf, plain)?);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let (stop, stopped) = oneshot::channel::<()>();
    let mut serving = JoinSet::from_iter([OtlpReceiver::new(store.clone(), limits(), [destination]).serve(listener, stopped.map(drop))]);
    assert_eq!(exporter(&endpoint, Protocol::HttpProtobuf, plain)?.send(&sent).await?, Delivery::Accepted { warning: None });
    let [left, sent] = [left, sent].map(|batch| format!("{batch:?}"));
    let expected = (vec![left, sent.clone()], vec![sent]);
    let mut seen = (Vec::new(), Vec::new());
    let arriving = async {
        while seen != expected {
            sleep(Duration::from_millis(10)).await;
            seen = (held(&collected).await?, held(&store).await?);
        }
        Ok::<_, Failure>(())
    };
    let arrived = timeout(Duration::from_secs(8), arriving).await;
    assert_eq!(seen, expected, "both arrive, and the one past its retention leaves once it is delivered");
    arrived??;
    stop.send(()).map_err(|()| "the receiver stopped by itself")?;
    serving.join_next().await.ok_or("the receiver was never started")???;
    Ok(())
}

#[tokio::test]
async fn a_receiver_that_is_its_own_destination_does_not_start() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://localhost:{}", listener.local_addr()?.port());
    let itself = ("collector".to_owned(), exporter(&endpoint, Protocol::HttpProtobuf, ("OTEL_EXPORTER_OTLP_COMPRESSION", "none"))?);
    let ended = timeout(Duration::from_secs(8), OtlpReceiver::new(store, limits(), [itself]).serve(listener, pending())).await?;
    assert_eq!(ended.map_err(|refused| refused.kind()), Err(io::ErrorKind::InvalidInput));
    Ok(())
}

#[tokio::test]
async fn the_receiver_counts_what_it_accepted_and_refused() -> Result<(), Failure> {
    let (_folder, _store, endpoint, _serving) = receiving(limits()).await?;
    let client = Client::new();
    let records = [(1, Content::Whole), (2, Content::Unreadable), (3, Content::Whole)];
    let torn = damaged(Protocol::HttpProtobuf, &batch(Signal::Logs, "shop", TORN, &records).encode(Protocol::HttpProtobuf)?);
    for body in [torn, vec![0x0F]] {
        client.post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(body).send().await?;
    }
    let scraped = scrape(&client, &format!("{endpoint}/metrics").parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, Resource::default()).await?;
    let counts = scraped.batch.metrics().filter_map(|(_, metric)| match metric.data.as_ref()? {
        Data::Sum(sum) => sum.data_points.first().and_then(|point| Some((metric.name.as_str(), (point.value?, text(&point.attributes, "reason"))))),
        _ => None,
    });
    let expected = [("accepted_records", 2, None), ("rejected_records", 1, None), ("refused_batches", 1, Some("content"))]
        .map(|(name, count, reason)| (format!("otlp_receiver_{name}_total"), (Value::AsInt(count), reason)));
    assert_eq!(counts.collect::<BTreeMap<_, _>>(), expected.iter().map(|(name, count)| (name.as_str(), *count)).collect());
    Ok(())
}

#[rstest]
#[case::found("batches?since=1970-01-01T00:00:00Z&service=shop", 8, StatusCode::OK, 1)]
#[case::of_another("batches?since=1970-01-01T00:00:00Z&service=mail", 8, StatusCode::OK, 0)]
#[case::beyond_the_report("series?contains=card", 8, StatusCode::BAD_REQUEST, 0)]
#[case::late("errors", 0, StatusCode::SERVICE_UNAVAILABLE, 0)]
#[tokio::test]
async fn queries_wait_for_their_turn_and_answer_as_json_or_say_what_is_wrong(#[case] query: &str, #[case] seconds: u64, #[case] status: StatusCode, #[case] records: usize) -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = receiving(Limits { timeout: Duration::from_secs(seconds), ..limits() }).await?;
    store.record(&gauge(&[("service.name", "shop")]), at(1), None, &[]).await?;
    let client = Client::new();
    for answer in join_all([(); 8].map(|()| client.get(format!("{endpoint}/query/{query}")).send())).await {
        let answer = answer?;
        assert_eq!(answer.status(), status);
        let page = answer.json::<serde_json::Value>().await.ok();
        assert_eq!(page.and_then(|held| held.get("records")?.as_array().map(Vec::len)).unwrap_or_default(), records);
    }
    Ok(())
}
