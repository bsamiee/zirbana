use core::{
    future::{pending, ready},
    num::NonZero,
    time::Duration,
};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, sync::Arc, sync::nonpoison::Mutex};

use axum::Router;
use axum::body::{Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::middleware::{Next, from_fn, map_request_with_state};
use futures::{FutureExt, StreamExt, future::join_all, stream};
use itertools::Itertools;
use opentelemetry_proto::tonic::common::v1::{AnyValue, ArrayValue, KeyValue, KeyValueList, any_value};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::{Gauge, Metric, NumberDataPoint, metric, number_data_point};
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
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_faults::{block_on, wire::served};
use zirbana_telemetry::export::{Destinations, Disposition};
use zirbana_telemetry::receive::{Limits, Refusal, Sink};
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{BatchFilter, ErrorGroup, Page, Query, QueueFilter, Retention, StoreError};
use zirbana_telemetry::{Acceptance, Batch, OtlpExporter, OtlpReceiver, Payload, Protocol, Provenance, ServiceIdentity, Signal, TelemetryStore};
use zirbana_telemetry::{prometheus::Scraper, prometheus::Target, signals::text};

use crate::fixtures::{ACCEPTED, Failure, PROTOBUF, SECOND, at, attributes, destinations, everything, exporter, line, listening, logs, metrics, replica, request, server, temporary_store, traces};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: usize = 4096;
const TORN: &str = "caf~~";
const JSON: &str = "application/json";
const MACHINES: [&str; 3] = ["first", "second", "near"];
const DECLARATIONS: [&[usize]; 4] = [&[0, 1], &[1, 0], &[0], &[1]];
const OUTSIDE: &str = "outside";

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
    Deliver(usize),
    Declare(&'static [usize]),
    Leave(&'static str),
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
    Ok(page.records.iter().map(|held| format!("{:?}", held.batch)).sorted_unstable().collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn limits() -> Limits { Limits { body_bytes: const { NonZero::new(LIMIT as u64).unwrap() }, requests: NonZero::<u16>::MIN, timeout: Duration::from_secs(8) } }

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let (record, deliver) = ((1..=2_u64).prop_map(Step::Record), (0..MACHINES.len()).prop_map(Step::Deliver));
    let (declare, leave) = (select(DECLARATIONS.to_vec()).prop_map(Step::Declare), select(vec!["first", "second"]).prop_map(Step::Leave));
    vec(prop_oneof![2 => record, 6 => deliver, 1 => declare, 1 => leave, 1 => Just(Step::Return)], 1..20)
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
            let data_points = records.iter().map(|&(second, content)| NumberDataPoint {
                attributes: described(content),
                time_unix_nano: second * SECOND,
                value: Some(number_data_point::Value::AsInt(second.cast_signed())),
                ..NumberDataPoint::default()
            });
            let data = Some(metric::Data::Gauge(Gauge { data_points: data_points.collect() }));
            metrics(&resource, [Metric { name: "jobs".to_owned(), unit: "{job}".to_owned(), data, ..Metric::default() }])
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
        let Acceptance { rejected, message, .. } = exporter.send(&signal_batch(signal, service, TORN, &records)).await?;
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
    assert_eq!(exporter.send(payload.clone()).await?, acceptance);
    let (arrived, message) = arrivals.try_recv()?;
    assert_eq!((format!("{arrived:?}"), message.protobuf.to_vec(), message.provenance), (format!("{batch:?}"), payload.protobuf.to_vec(), provenance));
    drop(arrivals);
    let refused = exporter.send(payload).await.map_err(|refused| refused.disposition());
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
#[case::provenance_nobody_can_read(PROTOBUF, ("otlp-provenance", r#"{"id":"torn"}"#), logs(&[], vec![line(1, "paid")]).encode(Protocol::HttpProtobuf).unwrap_or_default(), StatusCode::BAD_REQUEST)]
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
#[case::of_the_receiver(LIMIT, None)]
#[case::of_the_store(1, Some(NonZero::<u64>::MIN))]
#[tokio::test]
async fn a_batch_over_a_limit_is_refused_for_good_however_it_is_packed(
    #[case] length: usize,
    #[case] bytes: Option<NonZero<u64>>,
    #[values(Protocol::Grpc, Protocol::HttpProtobuf, Protocol::HttpJson)] protocol: Protocol,
    #[values("none", "gzip")] compression: &str,
) -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = start_receiver(limits()).await?;
    store.apply_retention([(Signal::Logs, Retention { age: Duration::from_hours(1), bytes, .. })], jiff::Timestamp::now()).await?;
    let exporter = exporter(&endpoint, protocol, &[("OTEL_EXPORTER_OTLP_COMPRESSION", compression)])?;
    let refused = exporter.send(&logs(&[], vec![line(1, &"x".repeat(length))])).await;
    assert_eq!(refused.map_err(|failure| failure.disposition()), Err(Disposition::Refused));
    Ok(())
}

#[tokio::test]
async fn a_receiver_passes_on_what_it_stores_as_it_came_and_what_an_earlier_run_left() -> Result<(), Failure> {
    const FIELD_OF_A_LATER_RELEASE: [u8; 2] = [15 << 3, 1];
    let ((_folder, store), (sender, mut collected)) = (temporary_store()?, mpsc::unbounded_channel());
    let collecting = async |State(sender): State<mpsc::UnboundedSender<Bytes>>, body: Bytes| sender.send(body).map_err(|closed| closed.to_string());
    let (collector, _collecting) = served(Router::new().fallback(collecting).with_state(sender)).await?;
    let (left, sent) = (logs(&[], vec![line(1, "left")]), logs(&[], vec![line(1, "sent")]).encode(Protocol::HttpProtobuf)?);
    let sent = [sent.as_slice(), &FIELD_OF_A_LATER_RELEASE].concat();
    store.with_destinations(["collector"]).record(&left, jiff::Timestamp::now(), None).await?;
    let (listener, endpoint) = listening().await?;
    let destination = ("collector".to_owned(), exporter(&collector, Protocol::HttpProtobuf, &[])?);
    let _serving = JoinSet::from_iter([server(&store, limits(), [destination]).serve(listener, pending())]);
    let answer = Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(sent.clone()).send().await?;
    assert_eq!(answer.status(), StatusCode::OK);
    let mut arrived = Vec::new();
    while arrived.len() < 2 {
        arrived.push(timeout(Duration::from_secs(8), collected.recv()).await?.ok_or("the collector ended")?);
    }
    assert_eq!(arrived, [left.encode(Protocol::HttpProtobuf)?, sent], "a batch that is read into messages loses the field");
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
        sender.with_destinations(["receiver"]).record(&logs(&[], vec![record]), origin, identity).await?;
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
    let (destination, now) = ("archive", jiff::Timestamp::now());
    let [first, second] = [0, 1].map(|offset| now + Duration::from_secs(offset));
    for (at, record) in [(first, "sending"), (second, "waiting")] {
        store.with_destinations([destination]).record(&logs(&[], vec![line(1, record)]), at, None).await?;
    }
    let (arrived, mut started) = watch::channel(());
    let reply = async |State(sender): State<watch::Sender<()>>| {
        sender.send_replace(());
        sender.closed().await;
        StatusCode::OK
    };
    let (endpoint, _serving) = served(Router::new().fallback(reply).with_state(arrived)).await?;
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
    for sent in join_all([(); 4].map(|()| exporter.send(&batch))).await {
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

#[property_test(config = Config { cases: Config::default().cases / 2, ..Config::default() })]
fn a_batch_reaches_every_declared_store_and_once_what_lies_behind_them(#[strategy = select(DECLARATIONS.to_vec())] initial: &'static [usize], #[strategy = steps()] steps: Vec<Step>) {
    block_on(async {
        let (now, arrived) = (jiff::Timestamp::now, Arc::<Mutex<Vec<String>>>::default());
        let answer = async |State(taken): State<Arc<Mutex<Vec<String>>>>, body: Bytes| {
            Batch::decode(Signal::Logs, Protocol::HttpProtobuf, &body).map(|batch| taken.lock().push(format!("{batch:?}"))).map_err(|failure| failure.to_string())
        };
        let (outside, _outside) = served(Router::new().fallback(answer).with_state(Arc::clone(&arrived))).await?;
        let (away, _away) = served(Router::new().fallback(async || "welcome")).await?;
        let (away, onward) = (replica(&away)?, exporter(&outside, Protocol::HttpProtobuf, &[])?);
        let opened = MACHINES.try_map(|_| temporary_store())?;
        let stores = opened.each_ref().map(|(_, store)| store);
        let router = |store: &TelemetryStore| server(store, limits(), [(OUTSIDE.to_owned(), onward.clone())]).router();
        let ((first, _first), (second, _second)) = (served(router(stores[0])).await?, served(router(stores[1])).await?);
        let urls = [first, second];
        let declare = async |declared: &'static [usize]| {
            let mut forwardings = Vec::new();
            for (machine, store) in stores.into_iter().enumerate() {
                let peers = declared.iter().filter(|place| **place != machine).map(|&place| Ok::<_, Failure>((MACHINES[place].to_owned(), Destinations::of_store(urls[place].parse()?))));
                let behind = declared.contains(&machine).then(|| Ok((OUTSIDE.to_owned(), destinations(&outside, Protocol::HttpProtobuf)?)));
                let subscriptions = peers.chain(behind).collect::<Result<Vec<_>, _>>()?;
                forwardings.push(store.subscribe(subscriptions, [], now()).await?.destinations);
            }
            Ok::<_, Failure>(forwardings)
        };
        let batch = |second| logs(&[], vec![line(second, "running")]);
        let (mut declared, mut forwardings, mut lost) = (initial, declare(initial).await?, BTreeSet::new());
        let settling = [Step::Deliver(2), Step::Deliver(0), Step::Deliver(1)].repeat(3);
        for step in steps.iter().copied().chain([Step::Return]).chain(settling) {
            match step {
                Step::Record(second) => {
                    stores[2].with_destinations(forwardings[2].keys()).record(&batch(second), now(), None).await?;
                }
                Step::Deliver(machine) => {
                    let deliveries = forwardings[machine].iter().map(async |(name, exporter)| stores[machine].deliver(if lost.contains(name.as_str()) { &away } else { exporter }, name, now()).await);
                    join_all(deliveries).await.into_iter().collect::<Result<Vec<_>, _>>()?;
                }
                Step::Declare(next) => (declared, forwardings) = (next, declare(next).await?),
                Step::Leave(name) => lost.extend([name]),
                Step::Return => lost.clear(),
            }
        }
        let sent = steps.iter().filter_map(|step| if let Step::Record(second) = step { Some(format!("{:?}", batch(*second))) } else { None }).sorted_unstable().dedup().collect::<Vec<_>>();
        assert_eq!(arrived.lock().iter().cloned().sorted_unstable().collect::<Vec<_>>(), sent, "what lies behind the stores");
        for &place in declared {
            assert_eq!(stored_batches(stores[place]).await?, sent, "the {} store", MACHINES[place]);
        }
        Ok(())
    })?;
}

#[tokio::test]
async fn a_store_promoted_over_its_own_passes_on_what_the_former_one_hands_back() -> Result<(), Failure> {
    let ((_archive, archive, endpoint, _serving), now) = (start_receiver(limits()).await?, jiff::Timestamp::now);
    let ((_former_folder, former), (_next_folder, next)) = (temporary_store()?, temporary_store()?);
    let onward = exporter(&endpoint, Protocol::HttpProtobuf, &[])?;
    let router = |store: &TelemetryStore| server(store, limits(), [("production".to_owned(), onward.clone())]).router();
    let ((former_url, _former), (next_url, _next)) = (served(router(&former)).await?, served(router(&next)).await?);
    let subscribe = async |store: &TelemetryStore, subscription| store.subscribe([("production".to_owned(), subscription)], [], now()).await;
    let [copied, relayed] = [("before", 1), ("current", 2)].map(|(release, second)| logs(&[("deployment.id", release)], vec![line(second, "running")]));
    next.record(&copied, now(), None).await?;
    former.with_destinations(["production"]).record(&copied, now(), None).await?;
    subscribe(&next, Destinations::of_store(former_url.parse()?)).await?;
    next.with_destinations(["production"]).record(&relayed, now(), None).await?;
    for _ in 0..2 {
        next.deliver(&replica(&former_url)?, "production", now()).await?;
    }

    subscribe(&next, destinations(&endpoint, Protocol::HttpProtobuf)?).await?;
    subscribe(&former, Destinations::of_store(next_url.parse()?)).await?;
    former.deliver(&replica(&next_url)?, "production", now()).await?;
    next.deliver(&onward, "production", now()).await?;
    assert_eq!(stored_batches(&archive).await?, [copied, relayed].map(|batch| format!("{batch:?}")), "the new store knew both, and owed neither before");
    let origin = ServiceIdentity { deployment: Some("before".to_owned()), ..ServiceIdentity::default() };
    let query = Query { origin, ..everything(BatchFilter { signal: Some(Signal::Logs), before: Some(i64::MAX), ..BatchFilter::default() }) };
    let history = fetch(&Client::new(), [&"http://127.0.0.1:9".parse()?, &next_url.parse()?], &query, limits()).await?;
    let read = history.log_records().map(|(resource, log)| (text(resource, "deployment.id"), log.time_unix_nano)).collect::<Vec<_>>();
    assert_eq!(read, [(Some("before"), SECOND)], "the store that answers has the history of the former one");
    Ok(())
}

#[tokio::test]
async fn a_machine_that_becomes_a_store_owes_outside_what_comes_back_to_it_alone() -> Result<(), Failure> {
    let ((_archive, archive, endpoint, _serving), now) = (start_receiver(limits()).await?, jiff::Timestamp::now);
    let ((_near_folder, near), (_store_folder, store)) = (temporary_store()?, temporary_store()?);
    let onward = exporter(&endpoint, Protocol::HttpProtobuf, &[])?;
    let router = |store: &TelemetryStore| server(store, limits(), [(OUTSIDE.to_owned(), onward.clone())]).router();
    let ((near_url, _near), (store_url, _store)) = (served(router(&near)).await?, served(router(&store)).await?);
    let batch = logs(&[], vec![line(1, "running")]);
    near.subscribe([("store".to_owned(), Destinations::of_store(store_url.parse()?))], [], now()).await?;
    near.with_destinations(["store"]).record(&batch, now(), None).await?;
    near.deliver(&replica(&store_url)?, "store", now()).await?;

    near.subscribe([(OUTSIDE.to_owned(), destinations(&endpoint, Protocol::HttpProtobuf)?)], [], now()).await?;
    near.with_destinations([OUTSIDE]).record(&batch, now(), None).await?;
    let repeated = near.deliver(&onward, OUTSIDE, now()).await?;
    assert_eq!((repeated.accepted, repeated.pending), (0, 0), "the store that took the batch owes it");
    store.subscribe([("near".to_owned(), Destinations::of_store(near_url.parse()?))], [], now()).await?;
    store.deliver(&replica(&near_url)?, "near", now()).await?;
    let returned = near.deliver(&onward, OUTSIDE, now()).await?;
    assert_eq!((returned.accepted, returned.pending), (1, 0), "the batch came back with its debt");
    assert_eq!(stored_batches(&archive).await?, [format!("{batch:?}")]);
    Ok(())
}

#[tokio::test]
async fn a_store_that_comes_back_empty_gets_the_history_and_one_that_leaves_gets_the_rest() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    let (now, destination) = (jiff::Timestamp::now, "production");
    let write = async |second, destinations: &[&str]| store.with_destinations(destinations.iter().copied()).record(&logs(&[], vec![line(second, "running")]), now(), None).await;
    let declared = [(destination.to_owned(), Destinations::of_store("http://history.internal:4318".parse()?))];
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
        assert_eq!(stored_batches(&history).await?, stored_batches(&store).await?, "the store of machine {second}");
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
async fn servers_that_name_each_other_pass_a_batch_once() -> Result<(), Failure> {
    let ((_near, near), (_far, far), now) = (temporary_store()?, temporary_store()?, jiff::Timestamp::now);
    let ((near_port, near_url), (far_port, far_url)) = (listening().await?, listening().await?);
    let (to_far, to_near) = (exporter(&far_url, Protocol::HttpProtobuf, &[])?, exporter(&near_url, Protocol::HttpProtobuf, &[])?);
    let routers = [(near_port, server(&near, limits(), [("far".to_owned(), to_far.clone())]).router()), (far_port, server(&far, limits(), [("near".to_owned(), to_near.clone())]).router())];
    let _serving = JoinSet::from_iter(routers.map(|(listener, router)| axum::serve(listener, router).into_future()));
    to_near.send(&logs(&[], vec![line(1, "running")])).await?;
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
        metric::Data::Sum(sum) => sum.data_points.first().and_then(|point| Some((metric.name.as_str(), (point.value?, text(&point.attributes, "reason"))))),
        _ => None,
    });
    let expected = [("accepted_records", 2, None), ("rejected_records", 1, None), ("refused_batches", 1, Some("content"))]
        .map(|(name, count, reason)| (format!("otlp_receiver_{name}_total"), (number_data_point::Value::AsInt(count), reason)));
    assert_eq!(counts.collect::<BTreeMap<_, _>>(), expected.iter().map(|(name, count)| (name.as_str(), *count)).collect());
    Ok(())
}

#[rstest]
#[case::found("batches?since=1970-01-01T00:00:00Z&service=shop&after=0", 8, StatusCode::OK, 1)]
#[case::of_another("batches?since=1970-01-01T00:00:00Z&service=mail", 8, StatusCode::OK, 0)]
#[case::beyond_the_report("series?contains=card", 8, StatusCode::BAD_REQUEST, 0)]
#[case::beyond_the_queues("exports?route=/cart", 8, StatusCode::BAD_REQUEST, 0)]
#[case::late("errors", 0, StatusCode::SERVICE_UNAVAILABLE, 0)]
#[tokio::test]
async fn queries_wait_for_their_turn_and_answer_as_json_or_say_what_is_wrong(#[case] query: &str, #[case] seconds: u64, #[case] status: StatusCode, #[case] records: usize) -> Result<(), Failure> {
    let (_folder, store, endpoint, _serving) = start_receiver(Limits { timeout: Duration::from_secs(seconds), ..limits() }).await?;
    store.record(&logs(&[("service.name", "shop")], vec![line(1, "paid")]), at(1), None).await?;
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
    let (endpoint, _serving) = served(Router::new().fallback(async move || (status, answer))).await?;
    let failure = fetch(&Client::new(), [&endpoint.parse()?], &Query::from(QueueFilter::default()), limits()).await.err().ok_or("no answer holds a queue")?;
    assert_eq!((matches!(failure, StoreError::Query(_)), matches!(failure, StoreError::Unanswered(_))), (is_refused, !is_refused), "{failure:?}");
    Ok(())
}

#[tokio::test]
async fn a_live_query_reports_what_any_process_stores_for_its_session_and_ends_with_the_receiver() -> Result<(), Failure> {
    let ((folder, store), (listener, endpoint)) = (temporary_store()?, listening().await?);
    let record = async |store: &TelemetryStore, session, message, second| {
        let failure = LogRecord { attributes: attributes(&[("exception.type", "Declined")]), ..line(second, message) };
        store.record(&logs(&[("session.id", session)], vec![failure]), jiff::Timestamp::now(), None).await
    };
    let (stop, stopped) = oneshot::channel::<()>();
    let mut serving = JoinSet::from_iter([server(&store, limits(), []).serve(listener, stopped.map(drop))]);
    record(&store, "mine", "before", 0).await?;
    let mut live = Client::new().get(format!("{endpoint}/query/errors?session=mine")).header(ACCEPT, "text/event-stream").send().await?;
    let mut told = async || {
        let reading = async {
            let mut event = String::new();
            while !event.ends_with("\n\n") {
                event.push_str(str::from_utf8(&live.chunk().await?.ok_or("the live query ended")?)?);
            }
            Ok::<_, Failure>(event)
        };
        let event = timeout(Duration::from_secs(8), reading).await??;
        let field = |name: &str| event.lines().find_map(|line| line.strip_prefix(name)).map(str::trim).ok_or("an event without its fields");
        let page = Page::<ErrorGroup>::deserialize(&mut Deserializer::from_str(field("data:")?))?;
        Ok::<_, Failure>((field("id:")?.parse::<i64>()?, page.after, page.records.into_iter().filter_map(|group| group.exception.message).collect::<Vec<_>>()))
    };
    assert_eq!(told().await?, (1, 1, vec!["before".to_owned()]));
    let other = TelemetryStore::new(&folder.path().join("history.sqlite"));
    record(&other, "theirs", "elsewhere", 0).await?;
    record(&other, "mine", "after", 0).await?;
    assert_eq!(told().await?, (3, 3, vec!["after".to_owned()]));
    record(&store, "mine", "long ago", 1).await?;
    assert_eq!(told().await?, (4, 4, vec!["long ago".to_owned()]), "what arrives is told whatever its own time says");
    stop.send(()).map_err(|()| "the receiver stopped by itself")?;
    timeout(Duration::from_secs(8), serving.join_next()).await?.ok_or("the receiver was never started")???;
    Ok(())
}
