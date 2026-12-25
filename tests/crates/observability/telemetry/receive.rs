use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, Read};

use axum::http::StatusCode;
use axum::http::header::{CONTENT_ENCODING, CONTENT_TYPE};
use flate2::Compression;
use flate2::read::GzEncoder;
use futures::{StreamExt, stream};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::Span;
use reqwest::{Body, Client};
use rstest::rstest;
use zirbana_telemetry::export::{Delivery, Destination, Destinations};
use zirbana_telemetry::prometheus::scrape;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, Protocol, TelemetryStore};

use crate::fixtures::{Failure, SECOND, at, attributes, gauge, history, line, logs, served, traces};

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMIT: NonZero<u32> = NonZero::new(4096).unwrap();
const PROTOBUF: &str = "application/x-protobuf";

const fn limits() -> Limits { Limits { body_bytes: LIMIT, requests: NonZero::<u16>::MIN, timeout: Duration::from_secs(8) } }

fn gzip(plain: &[u8]) -> io::Result<Vec<u8>> {
    let mut packed = Vec::new();
    GzEncoder::new(plain, Compression::default()).read_to_end(&mut packed)?;
    Ok(packed)
}

async fn held(store: &TelemetryStore) -> Result<Vec<String>, Failure> {
    let page = store.batches(&Query { since: Some(at(0)), ..Query::default() }, jiff::Timestamp::now()).await?;
    Ok(page.records.iter().rev().map(|held| format!("{:?}", held.batch)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn every_signal_arrives_as_it_was_sent(
    #[values(Protocol::Grpc, Protocol::HttpProtobuf, Protocol::HttpJson)] protocol: Protocol,
    #[values("none", "gzip")] compression: &str,
) -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let (endpoint, _serving) = served(OtlpReceiver::new(store.clone(), limits()).router()).await?;
    let destinations = Destinations::from(Destination { endpoint: endpoint.parse()?, protocol: Some(protocol) });
    let exporter = OtlpExporter::new(&destinations, [("OTEL_EXPORTER_OTLP_COMPRESSION".into(), compression.into())])?;
    let span = Span { trace_id: vec![7; 16], span_id: vec![9; 8], name: "checkout".to_owned(), start_time_unix_nano: SECOND, end_time_unix_nano: 2 * SECOND, ..Span::default() };
    let sent = [gauge(&[("service.name", "shop")]), logs(&[], vec![line(1, "declined")]), traces(&[], vec![span])];
    for batch in &sent {
        assert_eq!(exporter.send(batch).await?, Delivery::Accepted { warning: None });
    }
    assert_eq!(held(&store).await?, sent.map(|batch| format!("{batch:?}")));
    Ok(())
}

#[rstest]
#[case::bytes_of_no_message(PROTOBUF, "identity", Ok(vec![0x0F]), StatusCode::BAD_REQUEST)]
#[case::text_after_the_message("application/json", "identity", Ok(b"{} {}".to_vec()), StatusCode::BAD_REQUEST)]
#[case::media_type("text/plain", "identity", Ok(Vec::new()), StatusCode::UNSUPPORTED_MEDIA_TYPE)]
#[case::encoding(PROTOBUF, "br", Ok(Vec::new()), StatusCode::UNSUPPORTED_MEDIA_TYPE)]
#[case::size(PROTOBUF, "identity", Ok(vec![0; LIMIT.get() as usize + 1]), StatusCode::PAYLOAD_TOO_LARGE)]
#[case::size_once_unpacked(PROTOBUF, "gzip", gzip(&vec![0; 1 << 20]), StatusCode::PAYLOAD_TOO_LARGE)]
#[tokio::test]
async fn a_refused_body_stores_nothing_and_answers_in_the_type_of_its_request(
    #[case] media: &str,
    #[case] encoding: &str,
    #[case] body: io::Result<Vec<u8>>,
    #[case] expected: StatusCode,
) -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let (endpoint, _serving) = served(OtlpReceiver::new(store.clone(), limits()).router()).await?;
    let answer = Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, media).header(CONTENT_ENCODING, encoding).body(body?).send().await?;
    let stated = if media == "application/json" { media } else { PROTOBUF };
    assert_eq!((answer.status(), answer.headers()[CONTENT_TYPE].to_str()?), (expected, stated));
    assert_eq!(held(&store).await?, [""; 0]);
    Ok(())
}

#[tokio::test]
async fn a_sender_is_asked_to_retry_while_the_receiver_cannot_store() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let body = logs(&[], vec![line(1, "declined")]).encode(Protocol::HttpProtobuf)?;
    let ask = async |endpoint: &str, sent: Body| Ok::<_, Failure>(Client::new().post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(sent).send().await?.status());

    let (stuck, _stuck) = served(OtlpReceiver::new(TelemetryStore::new(folder.path()), limits()).router()).await?;
    assert_eq!(ask(&stuck, body.clone().into()).await?, StatusCode::SERVICE_UNAVAILABLE, "the history is a folder");

    let brief = Limits { timeout: Duration::from_millis(300), ..limits() };
    let (busy, _busy) = served(OtlpReceiver::new(store.clone(), brief).router()).await?;
    let (starting, started) = tokio::sync::oneshot::channel();
    let endless = Body::wrap_stream(stream::once(async move { starting.send(()).map(|()| body.into_iter().take(1).collect::<Vec<_>>()).map_err(|()| "nobody waits") }).chain(stream::once(pending())));
    let (slow, second) = tokio::join!(ask(&busy, endless), async {
        started.await?;
        ask(&busy, Vec::new().into()).await
    });
    assert_eq!((slow?, second?), (StatusCode::SERVICE_UNAVAILABLE, StatusCode::SERVICE_UNAVAILABLE), "one request holds the only slot until it times out");
    assert_eq!(ask(&busy, Vec::new().into()).await?, StatusCode::OK, "the slot is free again");
    Ok(())
}

#[tokio::test]
async fn the_receiver_counts_what_it_accepted_and_refused() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    let (endpoint, _serving) = served(OtlpReceiver::new(store, limits()).router()).await?;
    let client = Client::new();
    let two = logs(&[], vec![line(1, "first"), line(2, "second")]).encode(Protocol::HttpProtobuf)?;
    for body in [two, vec![0x0F]] {
        client.post(format!("{endpoint}/v1/logs")).header(CONTENT_TYPE, PROTOBUF).body(body).send().await?;
    }
    let resource = Resource { attributes: attributes(&[("service.name", "receiver")]), ..Resource::default() };
    let scraped = scrape(&client, &format!("{endpoint}/metrics").parse()?, Duration::from_secs(8), NonZero::<u64>::MAX, resource).await?;
    let Batch::Metrics(_) = &scraped.batch else { return Err("a scrape holds metrics".into()) };
    let counts = scraped.batch.metrics().filter_map(|(_, metric)| match metric.data.as_ref()? {
        Data::Sum(sum) => sum.data_points.first()?.value.map(|value| (metric.name.as_str(), value)),
        _ => None,
    });
    assert_eq!(counts.collect::<Vec<_>>(), [("otlp_receiver_accepted_records", Value::AsInt(2)), ("otlp_receiver_refused_batches", Value::AsInt(1))]);
    Ok(())
}

#[rstest]
#[case::found("/query/batches?since=1970-01-01T00:00:00Z&service=shop", StatusCode::OK, 1)]
#[case::of_another("/query/batches?since=1970-01-01T00:00:00Z&service=mail", StatusCode::OK, 0)]
#[case::beyond_the_report("/query/series?contains=card", StatusCode::BAD_REQUEST, 0)]
#[tokio::test]
async fn a_query_answers_as_json_or_names_what_it_cannot_apply(#[case] path: &str, #[case] status: StatusCode, #[case] records: usize) -> Result<(), Failure> {
    let (_folder, store) = history()?;
    store.record(&gauge(&[("service.name", "shop")]), at(1), None, &[]).await?;
    let (endpoint, _serving) = served(OtlpReceiver::new(store, limits()).router()).await?;
    let answer = Client::new().get(format!("{endpoint}{path}")).send().await?;
    assert_eq!(answer.status(), status);
    let held = answer.json::<serde_json::Value>().await.ok().and_then(|page| page.get("records")?.as_array().map(Vec::len));
    assert_eq!(held.unwrap_or_default(), records);
    Ok(())
}
