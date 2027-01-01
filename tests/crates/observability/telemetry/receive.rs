use core::{
    future::{pending, ready},
    num::NonZero,
    pin::pin,
    time::Duration,
};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, sync::Arc, sync::nonpoison::Mutex};

use axum::body::{Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::middleware::{Next, from_fn, map_request_with_state};
use futures::{FutureExt, StreamExt, future::join_all, stream};
use opentelemetry_proto::tonic::common::v1::{AnyValue, ArrayValue, KeyValue, KeyValueList, any_value};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::NumberDataPoint;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::trace::v1::Span;
use proptest::strategy::{Just, Strategy};
use proptest::{collection::vec, prop_oneof, property_test, sample::select, test_runner::Config};
use prost::Message;
use reqwest::{Body, Client};
use rstest::rstest;
use serde::Deserialize;
use serde_json::Deserializer;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use strum::VariantArray;
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_faults::{block_on, wire::served};
use zirbana_telemetry::export::{Destinations, Disposition};
use zirbana_telemetry::metrics::{Instrument, Observation, number};
use zirbana_telemetry::receive::{Limits, Refusal, Sink};
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{BatchFilter, ErrorGroup, JournalEntry, Page, Query, QueueFilter, Retention, StoreError, Subscription};
use zirbana_telemetry::{
    Acceptance, Batch, OtlpExporter, OtlpReceiver, Payload, Protocol, Provenance, ServiceIdentity, Signal, TelemetryStore, prometheus::Scraper, prometheus::Target, signals::text,
};

use crate::fixtures::{ACCEPTED, Failure, PROTOBUF, at, attributes, destinations, everything, exporter, gauge, line, listening, logs, metrics, replica, request, server, temporary_store, traces};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: usize = 4096;
const TORN: &str = "caf~~";
const JSON: &str = "application/json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Whole,
    Torn,
    Unreadable,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Record(u64),
    First,
    Second,
    Onward,
    Leave,
    Return,
}

struct Channel(mpsc::UnboundedSender<(Batch, Payload)>, Acceptance);

impl Sink for Channel {
    fn accept(&self, batch: Batch, payload: Payload) -> impl Future<Output = Result<Acceptance, Refusal>> {
        ready(self.0.send((batch, payload)).map(|()| self.1.clone()).map_err(|closed| Refusal::Storage(closed.to_string().into())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn stored_batches(store: &TelemetryStore) -> Result<Vec<String>, Failure> {
    let page = store.read(&everything(BatchFilter::default()), jiff::Timestamp::now()).await?;
    Ok(page.records.iter().rev().map(|held| format!("{:?}", held.batch)).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn limits() -> Limits { Limits { body_bytes: const { NonZero::new(LIMIT as u64).unwrap() }, requests: NonZero::<u16>::MIN, timeout: Duration::from_secs(8) } }

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let record = select(vec![1, 2]).prop_map(Step::Record);
    vec(prop_oneof![2 => record, 2 => Just(Step::First), 2 => Just(Step::Second), 2 => Just(Step::Onward), 1 => Just(Step::Leave), 1 => Just(Step::Return)], 1..20)
}

async fn start_receiver(limits: Limits) -> Result<(TempDir, TelemetryStore, String, JoinSet<io::Result<()>>), Failure> {
    let (folder, store) = temporary_store()?;
    let (endpoint, serving) = served(server(&store, limits, []).router()).await?;
    Ok((folder, store, endpoint, serving))
}

fn signal_batch(signal: Signal, service: &str, torn: &str, records: &[(u64, Content)]) -> Batch {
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
            let points = records.iter().flat_map(|&(second, content)| {
                let points = Observation { time: at(second), start: None }.points([], [("jobs", "{job}", Instrument::Gauge, Some(number(second)))]);
                points.map(move |(series, point)| (series, NumberDataPoint { attributes: described(content), ..point }))
            });
            metrics(&resource, zirbana_telemetry::metrics::metrics(points))
        }
    }
}

fn corrupt_message(protocol: Protocol, body: &[u8]) -> Vec<u8> {
    let (torn, ratio, unreadable) = match protocol {
        Protocol::HttpJson => (r"caf\ud83d~", "7.5", r#""7,5""#),
        Protocol::Grpc | Protocol::HttpProtobuf => ("caf\u{ff}~", "\u{21}\0\0\0\0\0\0\u{1e}\u{40}", "\u{27}\0\0\0\0\0\0\u{1e}\u{40}"),
    };
    let text = body.iter().map(|byte| char::from(*byte)).collect::<String>();
    text.replacen(TORN, "caf\u{ff}~", 1).replace(TORN, torn).replace(ratio, unreadable).chars().filter_map(|byte| u8::try_from(byte).ok()).collect()
}

async fn corrupt_request(State(protocol): State<Protocol>, request: Request) -> Result<Request, StatusCode> {
    let (head, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(Request::from_parts(head, corrupt_message(protocol, &body).into()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_batch_arrives_without_the_records_nobody_can_read_and_its_sender_hears_of_them(
    #[strategy = select(Signal::VARIANTS)] signal: Signal,
    #[strategy = select(Protocol::VARIANTS)] protocol: Protocol,
    #[strategy = select(vec!["none", "gzip"])] compression: &'static str,
    #[strategy = select(vec!["shop", TORN])] service: &'static str,
    #[strategy = vec(select(vec![Content::Whole, Content::Torn, Content::Unreadable]), 1..6)] contents: Vec<Content>,
) {
    block_on(async {
        let records = (1..).zip(contents).collect::<Vec<_>>();
        let (readable, unreadable) = records.iter().copied().partition::<Vec<_>, _>(|(_, content)| *content != Content::Unreadable);
        let is_sound = service != TORN && records.iter().all(|(_, content)| *content == Content::Whole);
        let (sender, mut arrivals) = mpsc::unbounded_channel();
        let router = OtlpReceiver::new(Channel(sender, ACCEPTED), Limits::default()).router().layer(map_request_with_state(protocol, corrupt_request));
        let (endpoint, _serving) = served(router).await?;
        let exporter = exporter(&endpoint, protocol, &[("OTEL_EXPORTER_OTLP_COMPRESSION", if is_sound { compression } else { "none" })])?;
        let Acceptance { rejected, message, .. } = exporter.send(&Payload::from(&signal_batch(signal, service, TORN, &records))).await?;
        assert_eq!((rejected, message.is_some()), (unreadable.len() as u64, !is_sound));
        let repaired = "caf\u{FFFD}~";
        let whole = signal_batch(signal, if service == TORN { repaired } else { service }, repaired, &readable);
        let (batch, payload) = arrivals.try_recv()?;
        let arrived = format!("{batch:?}");
        let expected = if readable.is_empty() { arrived.clone() } else { format!("{whole:?}") };
        assert_eq!((batch.record_count(), &arrived), (readable.len(), &expected));
        assert_eq!(format!("{:?}", Batch::decode(signal, Protocol::HttpProtobuf, &payload.protobuf)?), arrived, "the message holds what the batch does");
        Ok(())
    })?;
}

#[rstest]
#[tokio::test]
async fn a_program_receives_batches_without_a_store_and_its_sender_hears_what_became_of_them(
    #[values(Protocol::Grpc, Protocol::HttpProtobuf, Protocol::HttpJson)] protocol: Protocol,
) -> Result<(), Failure> {
    let acceptance = Acceptance { store: Some(Uuid::now_v7()), rejected: 1, message: Some("over the quota".to_owned()) };
    let (sender, mut arrivals) = mpsc::unbounded_channel();
    let (endpoint, _serving) = served(OtlpReceiver::new(Channel(sender, acceptance.clone()), limits()).router()).await?;
    let exporter = OtlpExporter::new(&Destinations { identify_batches: true, timeout: Duration::from_secs(1), ..destinations(&endpoint, protocol)? }, [])?;
    let batch = logs(&[], vec![line(1, "paid"), line(2, "declined")]);
    let provenance = Some(Provenance { id: Uuid::now_v7(), recorded: at(9), received: Some(at(3)) });
    let payload = Payload { provenance, ..Payload::from(&batch) };
    assert_eq!(exporter.send(&payload).await?, acceptance);
    let (arrived, message) = arrivals.try_recv()?;
    assert_eq!((format!("{arrived:?}"), message.protobuf.to_vec(), message.provenance), (format!("{batch:?}"), batch.to_protobuf(), provenance));
    drop(arrivals);
    let refused = exporter.send(&payload).await.map_err(|refused| refused.disposition());
    core::assert_matches!(refused, Err(Disposition::Retryable { .. }), "nobody takes batches any more");
    Ok(())
}

#[tokio::test]
async fn json_of_a_sender_that_leaves_out_empty_lists_is_read_whole() -> Result<(), Failure> {
    let (sender, mut arrivals) = mpsc::unbounded_channel();
    let (endpoint, _serving) = served(OtlpReceiver::new(Channel(sender, ACCEPTED), limits()).router()).await?;
    let sent = r#"{"resourceLogs":[{"scopeLogs":[{"logRecords":[{"attributes":[{"key":"tags","value":{"arrayValue":{}}},{"key":"labels","value":{"kvlistValue":{}}}]}]}]}]}"#;
    let answer = Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, JSON).body(sent).send().await?;
    assert_eq!((answer.status(), answer.text().await?.as_str()), (StatusCode::OK, "{}"));
    let (batch, _) = arrivals.try_recv()?;
    let values = batch.log_records().flat_map(|(_, log)| &log.attributes).map(|attribute| attribute.value.as_ref().and_then(|value| value.value.clone())).collect::<Vec<_>>();
    assert_eq!(values, [Some(any_value::Value::ArrayValue(ArrayValue::default())), Some(any_value::Value::KvlistValue(KeyValueList::default()))]);
    Ok(())
}

#[rstest]
#[case::bytes_of_no_message(PROTOBUF, ("content-encoding", "identity"), vec![0x0F], StatusCode::BAD_REQUEST)]
#[case::text_after_the_message(JSON, ("content-encoding", "identity"), b"{} {}".to_vec(), StatusCode::BAD_REQUEST)]
#[case::provenance_nobody_can_read(PROTOBUF, ("otlp-provenance", r#"{"id":"torn"}"#), logs(&[], vec![line(1, "paid")]).to_protobuf(), StatusCode::BAD_REQUEST)]
#[case::media_type("text/plain", ("content-encoding", "identity"), Vec::new(), StatusCode::UNSUPPORTED_MEDIA_TYPE)]
#[case::encoding(PROTOBUF, ("content-encoding", "br"), Vec::new(), StatusCode::UNSUPPORTED_MEDIA_TYPE)]
#[tokio::test]
async fn a_refused_body_stores_nothing_and_answers_in_the_type_of_its_request(
    #[case] media: &str,
    #[case] header: (&str, &str),
    #[case] body: Vec<u8>,
    #[case] expected: StatusCode,
) -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = start_receiver(limits()).await?;
    let answer = Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, media).header(header.0, header.1).body(body).send().await?;
    let stated = if media == JSON { media } else { PROTOBUF };
    assert_eq!((answer.status(), answer.headers()[CONTENT_TYPE].to_str()?), (expected, stated));
    let refusal = answer.bytes().await?;
    let described = if media == JSON {
        serde_json::Value::deserialize(&mut Deserializer::from_slice(&refusal))?.get("details").and_then(serde_json::Value::as_array).map_or(0, Vec::len)
    } else {
        tonic_types::Status::decode(refusal)?.details.len()
    };
    assert_eq!(described, usize::from(expected == StatusCode::BAD_REQUEST), "bad data alone is described");
    assert_eq!(stored_batches(&store).await?, [""; 0]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_batch_over_the_limit_is_refused_for_good_however_it_is_packed(
    #[values(Protocol::Grpc, Protocol::HttpProtobuf, Protocol::HttpJson)] protocol: Protocol,
    #[values("none", "gzip")] compression: &str,
) -> Result<(), Failure> {
    let (_folder, _store, endpoint, _serving) = start_receiver(limits()).await?;
    let batch = logs(&[], vec![line(1, &"x".repeat(LIMIT))]);
    let refused = exporter(&endpoint, protocol, &[("OTEL_EXPORTER_OTLP_COMPRESSION", compression)])?.send(&Payload::from(&batch)).await;
    core::assert_matches!(refused, Err(failure) if matches!(failure.disposition(), Disposition::Refused));
    Ok(())
}

#[tokio::test]
async fn a_batch_over_the_limit_of_the_store_is_refused_for_good() -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = start_receiver(limits()).await?;
    let limit = Retention { age: Duration::from_hours(1), bytes: Some(NonZero::<u64>::MIN), .. };
    store.apply_retention([(Signal::Logs, limit)], jiff::Timestamp::now()).await?;
    let refused = exporter(&endpoint, Protocol::HttpProtobuf, &[])?.send(&Payload::from(&logs(&[], vec![line(1, "declined")]))).await;
    assert_eq!(refused.map_err(|failure| failure.disposition()), Err(Disposition::Refused));
    Ok(())
}

#[tokio::test]
async fn a_sender_is_asked_to_retry_what_is_not_stored_and_others_wait_for_their_turn() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    let body = logs(&[], vec![line(1, "declined")]).encode(Protocol::HttpProtobuf)?;
    let ask = async |endpoint: &str, sent: Body| Ok::<_, Failure>(Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(sent).send().await?.status());

    let (stuck, _stuck) = served(server(&TelemetryStore::new(folder.path()), limits(), []).router()).await?;
    assert_eq!(ask(&stuck, body.clone().into()).await?, StatusCode::SERVICE_UNAVAILABLE, "the history is a folder");

    let brief = Limits { timeout: Duration::from_millis(300), ..limits() };
    let (slow, _slow) = served(server(&store, brief, []).router()).await?;
    let first = body.iter().take(1).copied().collect::<Vec<_>>();
    let endless = Body::wrap_stream(stream::once(async { Ok::<_, !>(first) }).chain(stream::pending()));
    assert_eq!(ask(&slow, endless).await?, StatusCode::SERVICE_UNAVAILABLE, "the rest of the batch never came");

    let (busy, _busy) = served(server(&store, limits(), []).router()).await?;
    for answer in join_all([(); 8].map(|()| ask(&busy, body.clone().into()))).await {
        assert_eq!(answer?, StatusCode::OK, "one request is in work, and the others wait");
    }
    assert_eq!(stored_batches(&store).await?.len(), 1, "a batch sent again is stored once");
    Ok(())
}

#[tokio::test]
async fn exports_that_wait_leave_their_connection_to_the_one_in_work() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (listener, endpoint) = listening().await?;
    let limits = Limits { body_bytes: Limits::default().body_bytes, ..limits() };
    let _serving = JoinSet::from_iter([server(&store, limits, []).serve(listener, pending())]);
    let exporter = exporter(&endpoint, Protocol::Grpc, &[("OTEL_EXPORTER_OTLP_TIMEOUT", "7000")])?;
    let batch = logs(&[], vec![line(1, &"declined ".repeat(20_000))]);
    let payload = Payload::from(&batch);
    for sent in join_all([(); 4].map(|()| exporter.send(&payload))).await {
        core::assert_matches!(sent?, Acceptance { rejected: 0, message: None, .. });
    }
    Ok(())
}

#[tokio::test]
async fn a_batch_that_arrived_is_stored_though_its_sender_left_and_the_receiver_stops() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    store.expire(at(1)).await?;
    let mut writer = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::raw_sql("BEGIN IMMEDIATE").execute(&mut writer).await?;
    let disconnect = async |request: Request, next: Next| {
        let (read, finished) = oneshot::channel();
        let observed = request.map(|body| {
            let end = stream::once(async move {
                _ = read.send(());
                None
            });
            axum::body::Body::from_stream(body.into_data_stream().chain(end.filter_map(ready)))
        });
        tokio::select! {
            response = next.run(observed) => response.status(),
            Ok(()) = finished => StatusCode::ACCEPTED,
        }
    };
    let receiver = server(&store, limits(), []);
    let (endpoint, _serving) = served(receiver.clone().router().layer(from_fn(disconnect))).await?;
    let record = line(1, "declined");
    let body = logs(&[], vec![record.clone()]).encode(Protocol::HttpProtobuf)?;
    let response = Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(body).send().await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let (listener, _) = listening().await?;
    let (stopped, committed) = tokio::join!(receiver.serve(listener, ready(())), sqlx::raw_sql("COMMIT").execute(&mut writer));
    committed?;
    stopped?;
    let page = store.read(&everything(BatchFilter::default()), jiff::Timestamp::now()).await?;
    assert_eq!(page.log_records().map(|(_, log)| log).collect::<Vec<_>>(), [&record]);
    Ok(())
}

#[tokio::test]
async fn a_receiver_passes_on_what_it_stores_and_what_an_earlier_run_left() -> Result<(), Failure> {
    let ((_near, store), (_far, collected)) = (temporary_store()?, temporary_store()?);
    let [left, sent] = ["left", "sent"].map(|text| logs(&[], vec![line(1, text)]));
    store.record(&left, jiff::Timestamp::now(), None, &["collector"]).await?;
    let (collector, _collecting) = served(server(&collected, limits(), []).router()).await?;
    let destination = ("collector".to_owned(), exporter(&collector, Protocol::HttpProtobuf, &[])?);
    let (listener, endpoint) = listening().await?;
    let (stop, stopped) = oneshot::channel::<()>();
    let mut serving = JoinSet::from_iter([server(&store, limits(), [destination]).serve(listener, stopped.map(drop))]);
    core::assert_matches!(exporter(&endpoint, Protocol::HttpProtobuf, &[])?.send(&Payload::from(&sent)).await?, Acceptance { rejected: 0, message: None, .. });
    let mut pages = pin!(collected.follow(everything(BatchFilter::default())));
    let mut arrived = 0;
    while arrived < 2 {
        arrived += timeout(Duration::from_secs(8), pages.next()).await?.ok_or("the follower ended")??.records.len();
    }
    let expected = [left, sent].map(|batch| format!("{batch:?}"));
    assert_eq!([stored_batches(&collected).await?, stored_batches(&store).await?], [&expected; 2], "both arrive and stay available on each side");
    stop.send(()).map_err(|()| "the receiver stopped by itself")?;
    serving.join_next().await.ok_or("the receiver was never started")???;
    Ok(())
}

#[tokio::test]
async fn a_slow_receiver_ages_batches_locally_but_orders_revisions_by_source() -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = start_receiver(limits()).await?;
    let exporter = replica(&endpoint)?;
    let identity = Some(Uuid::now_v7());
    let current = line(1, "corrected");
    let epoch = jiff::Timestamp::now() - Duration::from_secs(100);
    for (second, record) in [(110, current.clone()), (105, line(1, "superseded"))] {
        let (_source, sender) = temporary_store()?;
        let origin = epoch + Duration::from_secs(second);
        sender.record(&logs(&[], vec![record]), origin, identity, &["receiver"]).await?;
        let delivery = sender.deliver(&exporter, "receiver", origin).await?;
        assert_eq!(delivery.accepted, 1, "{delivery:?}");
    }
    let page = store.read(&everything(BatchFilter::default()), jiff::Timestamp::now()).await?;
    assert_eq!(page.log_records().map(|(_, log)| log).collect::<Vec<_>>(), [&current]);
    Ok(())
}

#[tokio::test]
async fn stopping_forwarding_settles_the_active_batch_and_leaves_the_next_one_queued() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let destination = "archive";
    let now = jiff::Timestamp::now();
    let [first, second] = [0, 1].map(|offset| now + Duration::from_secs(offset));
    for (at, record) in [(first, "sending"), (second, "waiting")] {
        store.record(&logs(&[], vec![line(1, record)]), at, None, &[destination]).await?;
    }
    let (arrived, mut started) = tokio::sync::watch::channel(());
    let reply = async |State(sender): State<tokio::sync::watch::Sender<()>>| {
        sender.send_replace(());
        sender.closed().await;
        StatusCode::OK
    };
    let (endpoint, _serving) = served(axum::Router::new().route("/v1/logs", axum::routing::post(reply)).with_state(arrived)).await?;
    let receiver = server(&store, limits(), [(destination.to_owned(), exporter(&endpoint, Protocol::HttpProtobuf, &[])?)]);
    let shutdown = async move {
        _ = started.changed().await;
    };
    timeout(limits().timeout, receiver.forward(shutdown)).await?;
    let queues = store.read(&Query::from(QueueFilter::default()), second).await?.records;
    let [remaining] = queues.as_slice() else { return Err(format!("{queues:?}").into()) };
    assert_eq!((remaining.pending, remaining.oldest, remaining.available), (1, Some(second), None));
    Ok(())
}

#[tokio::test]
async fn a_promoted_collector_inherits_the_unfinished_export_of_its_own_logs() -> Result<(), Failure> {
    let (_archive, archive, endpoint, _serving) = start_receiver(limits()).await?;
    let onward = exporter(&endpoint, Protocol::HttpProtobuf, &[])?;
    let (former_folder, former) = temporary_store()?;
    let (next_folder, next) = temporary_store()?;
    let destination = "production";
    let receiver = async |store: &TelemetryStore| served(server(store, limits(), [(destination.to_owned(), onward.clone())]).router()).await;
    let (old_url, old_service) = receiver(&former).await?;
    let now = jiff::Timestamp::now;
    let retained = line(1, "replaced");
    let pending = line(2, "running");
    let accepted = line(3, "exported before the move");
    let delivered = logs(&[], vec![accepted.clone()]);
    let confirmed = Some(Uuid::now_v7());
    let repeated = line(4, "requested after backfill");
    let replay = logs(&[], vec![repeated.clone()]);
    let replay_id = Some(Uuid::now_v7());
    next.record(&delivered, now(), confirmed, &[destination]).await?;
    next.deliver(&onward, destination, now()).await?;
    next.record(&replay, now(), replay_id, &[]).await?;
    former.record(&logs(&[("deployment.id", "previous")], vec![retained.clone()]), now(), None, &[]).await?;
    let outside = Subscription::Arrivals(destinations(&endpoint, Protocol::HttpProtobuf)?);
    let declared = |subscription: Subscription| [(destination.to_owned(), subscription)];
    next.subscribe(declared(Subscription::History(old_url.parse()?)), [], now()).await?;
    let current = || ServiceIdentity { deployment: Some("current".to_owned()), ..ServiceIdentity::default() };
    let entry = JournalEntry { position: Some("cursor".to_owned()), record: Some((current(), pending.clone())) };
    next.record_journal("containers", &[entry], now(), &[destination]).await?;
    next.deliver(&replica(&old_url)?, destination, now()).await?;
    next.record(&replay, now(), replay_id, &[destination]).await?;
    next.deliver(&replica(&old_url)?, destination, now()).await?;
    let identity = Some(Uuid::now_v7());
    let corrected = line(3, "corrected");
    let live = logs(&[], vec![corrected.clone()]);
    let earlier = now() - Duration::from_secs(1);
    former.record(&logs(&[], vec![line(3, "superseded")]), earlier, identity, &[destination]).await?;
    next.record(&live, earlier - Duration::from_secs(1), identity, &[destination]).await?;
    next.record(&live, now(), identity, &[destination]).await?;
    drop((old_service, former, next));
    let collector = TelemetryStore::new(&former_folder.path().join("history.sqlite"));
    let promoted = TelemetryStore::new(&next_folder.path().join("history.sqlite"));
    promoted.subscribe(declared(outside.clone()), [], now()).await?;
    let (new_url, _new_service) = receiver(&promoted).await?;
    let upstream = collector.subscribe(declared(Subscription::History(new_url.parse()?)), [], now()).await?.destinations.remove(destination).ok_or("the new store")?;
    collector.deliver(&upstream, destination, now()).await?;
    let origin = ServiceIdentity { deployment: Some("previous".to_owned()), ..ServiceIdentity::default() };
    let query = Query { origin, ..everything(BatchFilter { signal: Some(Signal::Logs), before: Some(i64::MAX), ..BatchFilter::default() }) };
    let history = fetch(&Client::new(), [&new_url.parse()?], &query, limits()).await?;
    assert_eq!(history.log_records().map(|(_, log)| log).collect::<Vec<_>>(), [&retained]);
    promoted.deliver(&onward, destination, now()).await?;
    promoted.subscribe(declared(outside), [], now()).await?;
    collector.record(&live, now(), identity, &[destination]).await?;
    promoted.record(&delivered, now(), confirmed, &[destination]).await?;
    collector.deliver(&upstream, destination, now()).await?;
    promoted.deliver(&onward, destination, now()).await?;
    let sent = archive.read(&everything(BatchFilter::default()), now()).await?;
    assert_eq!(sent.log_records().map(|(_, log)| log).collect::<Vec<_>>(), [&repeated, &pending, &corrected, &accepted]);
    Ok(())
}

#[tokio::test]
async fn what_a_former_store_owes_outside_arrives_once_through_the_store_in_its_place() -> Result<(), Failure> {
    const OUTSIDE: &str = "shop";
    const STORE: &str = "shop/new";
    let (_archive, archive, endpoint, _serving) = start_receiver(limits()).await?;
    let ((_former_folder, former), (_next_folder, next)) = (temporary_store()?, temporary_store()?);
    let (now, onward) = (jiff::Timestamp::now, exporter(&endpoint, Protocol::HttpProtobuf, &[])?);
    let arrivals = [(OUTSIDE.to_owned(), Subscription::Arrivals(destinations(&endpoint, Protocol::HttpProtobuf)?))];
    former.subscribe(arrivals.clone(), [], now()).await?;
    let [sent, owed] = [line(1, "sent before the move"), line(2, "owed at the move")];
    former.record(&logs(&[], vec![sent.clone()]), now(), None, &[OUTSIDE]).await?;
    former.deliver(&onward, OUTSIDE, now()).await?;
    former.record(&logs(&[], vec![owed.clone()]), now(), None, &[OUTSIDE]).await?;

    next.subscribe(arrivals, [], now()).await?;
    let (url, _receiving) = served(server(&next, limits(), [(OUTSIDE.to_owned(), onward.clone())]).router()).await?;
    let moved = [(STORE.to_owned(), Subscription::History(url.parse()?))];
    for _ in 0..3 {
        let forwarding = former.subscribe(moved.clone(), [], now()).await?;
        former.deliver(forwarding.destinations.get(STORE).ok_or("the store in its place")?, STORE, now()).await?;
        next.deliver(&onward, OUTSIDE, now()).await?;
    }
    let page = archive.read(&everything(BatchFilter::default()), now()).await?;
    let mut arrived = page.log_records().map(|(_, log)| log).collect::<Vec<_>>();
    arrived.sort_by_key(|log| log.time_unix_nano);
    assert_eq!(arrived, [&sent, &owed], "each batch once, whichever store it waited in");
    Ok(())
}

#[tokio::test]
async fn what_waits_for_a_store_that_left_arrives_outside_through_the_store_in_its_place() -> Result<(), Failure> {
    const OUTSIDE: &str = "shop";
    let (_archive, archive, endpoint, _serving) = start_receiver(limits()).await?;
    let ((_near_folder, near), (_next_folder, next)) = (temporary_store()?, temporary_store()?);
    let (now, onward) = (jiff::Timestamp::now, exporter(&endpoint, Protocol::HttpProtobuf, &[])?);
    next.subscribe([(OUTSIDE.to_owned(), Subscription::Arrivals(destinations(&endpoint, Protocol::HttpProtobuf)?))], [], now()).await?;
    let (url, _receiving) = served(server(&next, limits(), [(OUTSIDE.to_owned(), onward.clone())]).router()).await?;
    let waiting = line(1, "recorded while the store was away");
    near.subscribe([("east".to_owned(), Subscription::History("http://east.internal:4318".parse()?))], [], now()).await?;
    near.record(&logs(&[], vec![waiting.clone()]), now(), None, &["east"]).await?;
    near.subscribe([("west".to_owned(), Subscription::History(url.parse()?))], [], now()).await?;
    for _ in 0..3 {
        near.deliver(&replica(&url)?, "west", now()).await?;
        next.deliver(&onward, OUTSIDE, now()).await?;
    }
    let page = archive.read(&everything(BatchFilter::default()), now()).await?;
    assert_eq!(page.log_records().map(|(_, log)| log).collect::<Vec<_>>(), [&waiting], "once, though no store it was meant for had it");
    Ok(())
}

#[tokio::test]
async fn a_store_that_comes_back_empty_gets_the_history_and_one_that_leaves_gets_the_rest() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (now, destination) = (jiff::Timestamp::now, "production");
    let write = async |second, destinations: &[&str]| store.record(&logs(&[], vec![line(second, "running")]), now(), None, destinations).await;
    let declared = [(destination.to_owned(), Subscription::History("http://history.internal:4318".parse()?))];
    for second in 1..4 {
        write(second, &[]).await?;
    }
    store.subscribe(declared, [], now()).await?;
    let mut machines = Vec::new();
    for second in [4, 5] {
        let (folder, history, url, serving) = start_receiver(limits()).await?;
        write(second, &[destination]).await?;
        let exporter = replica(&url)?;
        let contact = store.deliver(&exporter, destination, now()).await?;
        let rest = store.deliver(&exporter, destination, now()).await?;
        assert_eq!((contact.accepted + rest.accepted, rest.pending), (second, 0), "every batch once: {contact:?}, {rest:?}");
        let [mut copied, mut kept] = [stored_batches(&history).await?, stored_batches(&store).await?];
        copied.sort_unstable();
        kept.sort_unstable();
        assert_eq!(copied, kept, "the store of machine {second}");
        machines.push((folder, exporter, serving));
    }
    write(6, &[destination]).await?;
    assert!(store.subscribe([], [], now()).await?.former.contains_key(destination), "it is served until it has all");
    write(7, &[]).await?;
    let (_, exporter, _) = machines.last().ok_or("two machines held the history")?;
    assert_eq!(store.deliver(exporter, destination, now()).await?.accepted, 1);
    assert!(store.subscribe([], [], now()).await?.former.is_empty());
    Ok(())
}

#[tokio::test]
async fn one_store_owes_a_batch_onward_and_the_others_hold_a_copy_whichever_of_them_answers() -> Result<(), Failure> {
    let ((_folder, collector), now) = (temporary_store()?, jiff::Timestamp::now);
    let onward = ("archive".to_owned(), exporter("http://archive.internal:4318", Protocol::HttpProtobuf, &[])?);
    let ((_first, first), (_second, second)) = (temporary_store()?, temporary_store()?);
    let [(first_url, _first_serving), (second_url, _second_serving)] =
        [served(server(&first, limits(), [onward.clone()]).router()).await?, served(server(&second, limits(), [onward]).router()).await?];
    let stores = [("first", &first_url), ("second", &second_url)].try_map(|(name, url)| Ok::<_, Failure>((name.to_owned(), Subscription::History(url.parse()?))))?;
    collector.subscribe(stores, [], now()).await?;
    let send = async |at: u64| collector.record(&logs(&[], vec![line(at, "running")]), now(), None, &["first", "second"]).await;
    let deliver = async |name: &str, url: &str| Ok::<_, Failure>(collector.deliver(&replica(url)?, name, now()).await?.accepted);
    let owed = async |store: &TelemetryStore| {
        let queues = store.read(&Query::from(QueueFilter { signal: Some(Signal::Logs) }), now()).await?.records;
        Ok::<_, Failure>((stored_batches(store).await?.len(), queues.iter().map(|queue| queue.pending).sum::<u64>()))
    };

    send(1).await?;
    assert_eq!([deliver("second", &second_url).await?, deliver("first", &first_url).await?, deliver("second", &second_url).await?], [0, 1, 1], "the second store waits for the first");
    assert_eq!([owed(&first).await?, owed(&second).await?], [(1, 1), (1, 0)]);

    send(2).await?;
    let nobody = exporter("http://127.0.0.1:9", Protocol::HttpProtobuf, &[("OTEL_EXPORTER_OTLP_TIMEOUT", "500")])?;
    assert_eq!(collector.deliver(&nobody, "first", now()).await?.accepted, 0, "the first store is away");
    assert_eq!([deliver("second", &second_url).await?, deliver("first", &first_url).await?], [1, 1], "the second store takes the batch, and the first one gets a copy");
    assert_eq!([owed(&first).await?, owed(&second).await?], [(2, 1), (2, 1)]);
    Ok(())
}

#[property_test(config = Config { cases: Config::default().cases / 2, ..Config::default() })]
fn a_batch_reaches_both_stores_and_once_what_lies_behind_them(#[strategy = steps()] steps: Vec<Step>) {
    block_on(async {
        let ((_near, collector), (_first, first), (_second, second)) = (temporary_store()?, temporary_store()?, temporary_store()?);
        let (now, arrived) = (jiff::Timestamp::now, Arc::<Mutex<Vec<String>>>::default());
        let answer = async |State(taken): State<Arc<Mutex<Vec<String>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| taken.lock().push(format!("{batch:?}"))).map_err(|failure| failure.to_string())
        };
        let (behind, _behind) = served(axum::Router::new().fallback(answer).with_state(Arc::clone(&arrived))).await?;
        let onward = exporter(&behind, Protocol::HttpProtobuf, &[])?;
        let router = |store: &TelemetryStore| server(store, limits(), [("archive".to_owned(), onward.clone())]).router();
        let ((first_url, _first_serving), (second_url, _second_serving)) = (served(router(&first)).await?, served(router(&second)).await?);
        let (away, _away) = served(axum::Router::new().fallback(async || "welcome")).await?;
        let (away, stores) = (replica(&away)?, [("first", &first_url), ("second", &second_url)]);
        let stores = stores.try_map(|(name, url)| Ok::<_, Failure>((name.to_owned(), Subscription::History(url.parse()?))))?;
        let forwarding = collector.subscribe(stores, [], now()).await?;
        let [to_first, to_second] = ["first", "second"].map(|name| forwarding.destinations.get(name));
        let (to_first, to_second) = to_first.zip(to_second).ok_or("an exporter for each store")?;
        let (batch, mut is_away) = (|second| logs(&[], vec![line(second, "running")]), false);
        let settling = [Step::Return, Step::First, Step::Second, Step::Onward].repeat(3);
        for step in steps.iter().chain(&settling) {
            match step {
                Step::Record(second) => _ = collector.record(&batch(*second), now(), None, &["first", "second"]).await?,
                Step::Leave => is_away = true,
                Step::Return => is_away = false,
                Step::First => drop(collector.deliver(if is_away { &away } else { to_first }, "first", now()).await?),
                Step::Second => drop(collector.deliver(to_second, "second", now()).await?),
                Step::Onward =>
                    for store in [&first, &second] {
                        store.deliver(&onward, "archive", now()).await?;
                    },
            }
        }
        let sent = steps.iter().filter_map(|step| if let Step::Record(second) = step { Some(format!("{:?}", batch(*second))) } else { None }).collect::<BTreeSet<_>>();
        let sorted = |mut batches: Vec<String>| {
            batches.sort_unstable();
            batches
        };
        let read = [stored_batches(&first).await?, stored_batches(&second).await?, arrived.lock().clone()].map(sorted);
        assert_eq!(read, [(); 3].map(|()| sent.iter().cloned().collect::<Vec<_>>()), "the first store, the second one, and what lies behind them");
        Ok(())
    })?;
}

#[tokio::test]
async fn servers_that_name_each_other_pass_a_batch_once() -> Result<(), Failure> {
    let ((_near, near), (_far, far), now) = (temporary_store()?, temporary_store()?, jiff::Timestamp::now);
    let ((near_port, near_url), (far_port, far_url)) = (listening().await?, listening().await?);
    let (to_far, to_near) = (exporter(&far_url, Protocol::HttpProtobuf, &[])?, exporter(&near_url, Protocol::HttpProtobuf, &[])?);
    let routers = [(near_port, server(&near, limits(), [("far".to_owned(), to_far.clone())]).router()), (far_port, server(&far, limits(), [("near".to_owned(), to_near.clone())]).router())];
    let _serving = JoinSet::from_iter(routers.map(|(listener, router)| axum::serve(listener, router).into_future()));
    to_near.send(&Payload::from(&logs(&[], vec![line(1, "running")]))).await?;
    let mut passes = Vec::new();
    for _ in 0..2 {
        passes.push([near.deliver(&to_far, "far", now()).await?.accepted, far.deliver(&to_near, "near", now()).await?.accepted]);
    }
    assert_eq!(passes, [[1, 1], [0, 0]], "each knows the batch when it comes back");
    assert_eq!([stored_batches(&near).await?.len(), stored_batches(&far).await?.len()], [1, 1]);
    Ok(())
}

#[tokio::test]
async fn a_receiver_that_is_its_own_destination_does_not_start() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (listener, endpoint) = listening().await?;
    let itself = ("collector".to_owned(), exporter(&endpoint.replace("127.0.0.1", "localhost"), Protocol::HttpProtobuf, &[])?);
    let ended = timeout(Duration::from_secs(8), server(&store, limits(), [itself]).serve(listener, pending())).await?;
    assert_eq!(ended.map_err(|refused| refused.kind()), Err(io::ErrorKind::InvalidInput));
    Ok(())
}

#[tokio::test]
async fn the_receiver_counts_what_it_accepted_and_refused() -> Result<(), Failure> {
    let (_folder, _store, endpoint, _serving) = start_receiver(limits()).await?;
    let client = Client::new();
    let records = [(1, Content::Whole), (2, Content::Unreadable), (3, Content::Whole)];
    let torn = corrupt_message(Protocol::HttpProtobuf, &signal_batch(Signal::Logs, "shop", TORN, &records).encode(Protocol::HttpProtobuf)?);
    for body in [torn, vec![0x0F]] {
        client.post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(body).send().await?;
    }
    let scraped = Scraper::new("receiver").scrape(&format!("{endpoint}/metrics").parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, Target::default()).await?;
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
#[case::beyond_the_queues("exports?route=/cart", 8, StatusCode::BAD_REQUEST, 0)]
#[case::late("errors", 0, StatusCode::SERVICE_UNAVAILABLE, 0)]
#[tokio::test]
async fn queries_wait_for_their_turn_and_answer_as_json_or_say_what_is_wrong(#[case] query: &str, #[case] seconds: u64, #[case] status: StatusCode, #[case] records: usize) -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = start_receiver(Limits { timeout: Duration::from_secs(seconds), ..limits() }).await?;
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

#[rstest]
#[case::refused(StatusCode::BAD_REQUEST, "no such field", true)]
#[case::busy(StatusCode::TOO_MANY_REQUESTS, "later", false)]
#[case::failed(StatusCode::SERVICE_UNAVAILABLE, "later", false)]
#[case::page_of_a_proxy(StatusCode::OK, "welcome", false)]
#[case::over_the_limit(StatusCode::OK, &"[".repeat(LIMIT + 1), false)]
#[tokio::test]
async fn a_query_that_was_refused_differs_from_one_nobody_answered(#[case] status: StatusCode, #[case] text: &str, #[case] is_refused: bool) -> Result<(), Failure> {
    let answer = text.to_owned();
    let (endpoint, _serving) = served(axum::Router::new().fallback(async move || (status, answer))).await?;
    let failure = fetch(&Client::new(), [&endpoint.parse()?], &Query::from(QueueFilter::default()), limits()).await.err().ok_or("no answer holds a queue")?;
    assert_eq!((matches!(failure, StoreError::Query(_)), matches!(failure, StoreError::Unanswered(_))), (is_refused, !is_refused), "{failure:?}");
    Ok(())
}

#[tokio::test]
async fn a_live_query_reports_what_arrives_and_ends_with_the_receiver() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (listener, endpoint) = listening().await?;
    let (stop, stopped) = oneshot::channel::<()>();
    let mut serving = JoinSet::from_iter([server(&store, limits(), []).serve(listener, stopped.map(drop))]);
    let mut live = Client::new().get(format!("{endpoint}/query/errors?after=0")).header(ACCEPT, "text/event-stream").send().await?;
    let failure = LogRecord { time_unix_nano: 0, severity_number: 17, ..line(0, "declined") };
    store.record(&logs(&[], vec![failure]), jiff::Timestamp::now(), None, &[]).await?;
    let reading = async {
        let mut text = String::new();
        while !text.ends_with("\n\n") {
            text.push_str(str::from_utf8(&live.chunk().await?.ok_or("the live query ended")?)?);
        }
        Ok::<_, Failure>(text)
    };
    let event = timeout(Duration::from_secs(8), reading).await??;
    let data = event.lines().find_map(|line| line.strip_prefix("data:")).ok_or("an event without data")?;
    let page = Page::<ErrorGroup>::deserialize(&mut Deserializer::from_str(data))?;
    assert_eq!((page.after, page.records.iter().map(|group| group.exception.message.as_deref()).collect::<Vec<_>>()), (1, vec![Some("declined")]));
    assert!(event.lines().any(|line| line.replace(' ', "") == "id:1"), "{event}");
    stop.send(()).map_err(|()| "the receiver stopped by itself")?;
    timeout(Duration::from_secs(8), serving.join_next()).await?.ok_or("the receiver was never started")???;
    Ok(())
}
