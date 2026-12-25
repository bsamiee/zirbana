use core::error::Error;
use core::iter;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, Read};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::serve::Listener;
use flate2::Compression;
use flate2::read::ZlibEncoder;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimePrinter;
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceResponse};
use prost::Message;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rstest::rstest;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Barrier;
use tokio::task::JoinSet;
use tokio::time::sleep;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use tokio_rustls::server::TlsStream;
use tokio_rustls::{TlsAcceptor, rustls};
use tonic::codec::{CompressionEncoding, EncodeBody, SingleMessageCompressionOverride};
use tonic::{Code, Status};
use tonic_prost::ProstEncoder;
use tonic_types::{ErrorDetails, StatusExt};
use zirbana_faults::{Fault, sweep};
use zirbana_telemetry::export::{Delivery, DeliveryError, Destination, Destinations};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, Protocol};

use crate::fixtures::{Failure, at, gauge, history, line, logs, served};

// --- [FIXTURES] ------------------------------------------------------------------------

const PROTOBUF: &str = "application/x-protobuf";
const LATER: Duration = Duration::from_mins(1);

fn note(text: &str) -> Batch { logs(&[], vec![line(1, text), line(2, text)]) }

fn over(endpoint: &str, protocol: Protocol) -> Result<Destinations, Failure> { Ok(Destination { endpoint: endpoint.parse()?, protocol: Some(protocol) }.into()) }

fn receipt(rejected_log_records: i64, error_message: &str) -> ExportLogsServiceResponse {
    ExportLogsServiceResponse { partial_success: Some(ExportLogsPartialSuccess { rejected_log_records, error_message: error_message.to_owned() }) }
}

fn partial(rejected: i64, reason: &str) -> Response { ([(CONTENT_TYPE, PROTOBUF)], receipt(rejected, reason).encode_to_vec()).into_response() }

fn grpc_partial(rejected: i64, reason: &str) -> Response {
    let reply = stream::iter([Ok::<_, Status>(receipt(rejected, reason))]);
    let packed = EncodeBody::new_server(ProstEncoder::default(), reply, Some(CompressionEncoding::Gzip), SingleMessageCompressionOverride::default(), None);
    ([("content-type", "application/grpc"), ("grpc-encoding", "gzip")], Body::new(packed)).into_response()
}

fn http(status: StatusCode) -> Response { (status, [(RETRY_AFTER, LATER.as_secs().to_string())]).into_response() }

fn overloaded_until(later: Timestamp) -> Response { (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, DateTimePrinter::new().timestamp_to_rfc9110_string(&later).unwrap_or_default())]).into_response() }

fn broken_off() -> Response {
    let ended = stream::once(async {
        sleep(Duration::from_millis(100)).await;
        Err(io::ErrorKind::ConnectionReset.into())
    });
    Body::from_stream(stream::iter([Ok::<_, io::Error>("half")]).chain(ended)).into_response()
}

fn grpc(code: Code) -> Response { Status::new(code, "answered").into_http::<Body>() }

fn oversized() -> Response { Status::out_of_range("Error, decoded message length too large: found 9 bytes, the limit is: 4 bytes").into_http::<Body>() }

fn throttled() -> Response { Status::with_error_details(Code::ResourceExhausted, "quota", ErrorDetails::with_retry_info(Some(LATER))).into_http::<Body>() }

type Answers = Arc<Mutex<Vec<Response>>>;

async fn answering(first: Response) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let answer = async |State(answers): State<Answers>| answers.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_default();
    served(Router::new().route("/v1/metrics", post(async || ())).fallback(answer).with_state(Arc::new(Mutex::new(vec![first])))).await
}

struct Secured(TcpListener, TlsAcceptor);

impl Listener for Secured {
    type Addr = SocketAddr;
    type Io = TlsStream<TcpStream>;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Ok((stream, address)) = self.0.accept().await
                && let Ok(secured) = self.1.accept(stream).await
            {
                break (secured, address);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> { self.0.local_addr() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Accepted,
    Refused(u64),
    Waiting,
}

#[rstest]
#[case::accepted(Protocol::HttpProtobuf, http(StatusCode::OK), Outcome::Accepted)]
#[case::accepted_with_a_warning(Protocol::HttpProtobuf, partial(0, "retention shortened"), Outcome::Accepted)]
#[case::accepted_in_part(Protocol::HttpProtobuf, partial(1, "series limit"), Outcome::Refused(1))]
#[case::accepted_in_part_counted_otherwise(Protocol::HttpProtobuf, partial(3, "series limit"), Outcome::Refused(3))]
#[case::broken_off_and_sent_again(Protocol::HttpProtobuf, broken_off(), Outcome::Accepted)]
#[case::page_of_a_proxy(Protocol::HttpProtobuf, "welcome".into_response(), Outcome::Waiting)]
#[case::malformed(Protocol::HttpProtobuf, http(StatusCode::BAD_REQUEST), Outcome::Refused(2))]
#[case::too_large(Protocol::HttpProtobuf, http(StatusCode::PAYLOAD_TOO_LARGE), Outcome::Refused(2))]
#[case::failed_for_good(Protocol::HttpProtobuf, http(StatusCode::INTERNAL_SERVER_ERROR), Outcome::Refused(2))]
#[case::credentials(Protocol::HttpProtobuf, http(StatusCode::UNAUTHORIZED), Outcome::Waiting)]
#[case::path(Protocol::HttpProtobuf, http(StatusCode::NOT_FOUND), Outcome::Waiting)]
#[case::throttled(Protocol::HttpProtobuf, http(StatusCode::TOO_MANY_REQUESTS), Outcome::Waiting)]
#[case::overloaded(Protocol::HttpProtobuf, http(StatusCode::SERVICE_UNAVAILABLE), Outcome::Waiting)]
#[case::overloaded_until_a_date(Protocol::HttpProtobuf, overloaded_until(Timestamp::now() + LATER), Outcome::Waiting)]
#[case::grpc_accepted_in_part_and_packed(Protocol::Grpc, grpc_partial(1, "series limit"), Outcome::Refused(1))]
#[case::grpc_malformed(Protocol::Grpc, grpc(Code::InvalidArgument), Outcome::Refused(2))]
#[case::grpc_too_large(Protocol::Grpc, grpc(Code::ResourceExhausted), Outcome::Refused(2))]
#[case::grpc_too_large_for_tonic(Protocol::Grpc, oversized(), Outcome::Refused(2))]
#[case::grpc_failed_for_good(Protocol::Grpc, grpc(Code::Internal), Outcome::Refused(2))]
#[case::grpc_page_of_a_proxy(Protocol::Grpc, "welcome".into_response(), Outcome::Waiting)]
#[case::grpc_throttled(Protocol::Grpc, throttled(), Outcome::Waiting)]
#[case::grpc_credentials(Protocol::Grpc, grpc(Code::Unauthenticated), Outcome::Waiting)]
#[tokio::test]
async fn an_answer_decides_whether_a_batch_is_settled_or_waits(#[case] protocol: Protocol, #[case] answer: Response, #[case] expected: Outcome) -> Result<(), Failure> {
    let (_folder, store) = history()?;
    store.record(&note("first"), at(9), None, &["collector"]).await?;
    let (endpoint, _serving) = answering(answer).await?;
    let exporter = OtlpExporter::new(&over(&endpoint, protocol)?, [])?;
    let export = store.deliver(&exporter, "collector").await?;
    let outcome = match (export.accepted, export.refused.as_slice(), export.pending) {
        (1, [], 0) => Outcome::Accepted,
        (0, [refused], 0) => Outcome::Refused(refused.records),
        (0, [], 1) => Outcome::Waiting,
        _ => return Err(format!("{export:?}").into()),
    };
    assert_eq!(outcome, expected);
    if protocol != Protocol::Grpc {
        let again = store.deliver(&exporter, "collector").await?;
        assert_eq!(again.accepted, u64::from(expected == Outcome::Waiting), "a waiting batch is sent again, and no other");
    }
    Ok(())
}

#[tokio::test]
async fn a_signal_that_waits_holds_back_no_other() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    for batch in [note("first"), note("second"), gauge(&[])] {
        store.record(&batch, at(9), None, &["collector"]).await?;
    }
    let (endpoint, _serving) = answering(http(StatusCode::SERVICE_UNAVAILABLE)).await?;
    let exporter = OtlpExporter::new(&over(&endpoint, Protocol::HttpProtobuf)?, [])?;
    let [first, second] = [store.deliver(&exporter, "collector").await?, store.deliver(&exporter, "collector").await?];
    assert_eq!([(first.accepted, first.pending), (second.accepted, second.pending)], [(1, 2), (2, 0)]);
    Ok(())
}

#[tokio::test]
async fn signals_are_sent_at_the_same_time() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    for batch in [note("first"), gauge(&[])] {
        store.record(&batch, at(9), None, &["collector"]).await?;
    }
    let both = Arc::new(Barrier::new(2));
    let answer = move || {
        let both = Arc::clone(&both);
        async move {
            both.wait().await;
        }
    };
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let short = ("OTEL_EXPORTER_OTLP_TIMEOUT".into(), "2000".into());
    let export = store.deliver(&OtlpExporter::new(&over(&endpoint, Protocol::HttpProtobuf)?, [short])?, "collector").await?;
    assert_eq!((export.accepted, export.pending), (2, 0), "each is answered once the other has arrived");
    Ok(())
}

#[tokio::test]
async fn a_batch_is_passed_on_as_it_is_stored() -> Result<(), Failure> {
    let (folder, store) = history()?;
    store.record(&note("first"), at(9), None, &["collector"]).await?;
    let field_of_a_later_release = [15 << 3, 1];
    let stored = [note("first").encode(Protocol::HttpProtobuf)?.as_slice(), &field_of_a_later_release].concat();
    let mut packed = Vec::new();
    ZlibEncoder::new(stored.as_slice(), Compression::default()).read_to_end(&mut packed)?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::query("UPDATE telemetry_batch SET payload = ?").bind(packed).execute(&mut file).await?;
    let arrived = Arc::<Mutex<Vec<Bytes>>>::default();
    let answer = async |State(taken): State<Arc<Mutex<Vec<Bytes>>>>, body: Bytes| taken.lock().unwrap_or_else(PoisonError::into_inner).push(body);
    let (endpoint, _serving) = served(Router::new().fallback(answer).with_state(Arc::clone(&arrived))).await?;
    let export = store.deliver(&OtlpExporter::new(&over(&endpoint, Protocol::HttpProtobuf)?, [])?, "collector").await?;
    assert_eq!((export.accepted, arrived.lock().unwrap_or_else(PoisonError::into_inner).as_slice()), (1, [Bytes::from(stored)].as_slice()), "a batch that is read into messages loses the field");
    Ok(())
}

#[tokio::test]
async fn a_page_in_place_of_a_reason_is_kept_in_part() -> Result<(), Failure> {
    let (_folder, store) = history()?;
    store.record(&note("first"), at(9), None, &["collector"]).await?;
    let (endpoint, _serving) = answering((StatusCode::BAD_REQUEST, "page ".repeat(4096)).into_response()).await?;
    let export = store.deliver(&OtlpExporter::new(&over(&endpoint, Protocol::HttpProtobuf)?, [])?, "collector").await?;
    let kept = export.refused.iter().map(|refused| refused.reason.matches("page").count()).collect::<Vec<_>>();
    assert_eq!(kept, [819], "4 KiB of it");
    Ok(())
}

#[tokio::test]
async fn a_file_that_is_no_certificate_is_named_by_its_variable() -> Result<(), Failure> {
    let (folder, _store) = history()?;
    let file = folder.path().join("client.pem");
    fs_err::write(&file, "no certificate")?;
    let variables = ["OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE", "OTEL_EXPORTER_OTLP_CLIENT_KEY"].map(|name| (name.into(), file.clone().into_os_string()));
    let refused = OtlpExporter::new(&Destinations::default(), variables).err();
    core::assert_matches!(refused, Some(DeliveryError::Setting { name, .. }) if name == "OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_delivery_cut_at_any_request_loses_no_batch(#[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Failure> {
    let cut = sweep(fault, 4, async |line| -> Result<(), DeliveryFailure> {
        let ((_near, store), (_far, collected)) = (history()?, history()?);
        let sent = ["first", "second", "third"].map(note);
        for batch in &sent {
            store.record(batch, at(9), None, &["collector"]).await?;
        }
        let receiver = OtlpReceiver::new(collected.clone(), Limits::default());
        let (sound, _sound) = served(receiver.clone().router()).await?;
        let wire = Arc::clone(line);
        let cutting = from_fn(move |request: Request, next: Next| {
            let wire = Arc::clone(&wire);
            async move { wire.call(async { Ok(next.run(request).await) }, || http(StatusCode::SERVICE_UNAVAILABLE)).await.unwrap_or_else(|lost| lost) }
        });
        let (torn, _torn) = served(receiver.router().layer(cutting)).await?;
        let exporter = |endpoint: &str| Ok::<_, Failure>(OtlpExporter::new(&over(endpoint, Protocol::HttpProtobuf)?, [])?);
        let ended = line.until_killed(store.deliver(&exporter(&torn)?, "collector")).await;
        let whole = exporter(&sound)?;
        store.deliver(&whole, "collector").await?;
        assert_eq!(store.deliver(&whole, "collector").await?.accepted, 0, "a settled batch is not sent again");
        let mut arrived =
            collected.batches(&Query { since: Some(at(0)), ..Query::default() }, jiff::Timestamp::now()).await?.records.into_iter().rev().map(|held| format!("{:?}", held.batch)).collect::<Vec<_>>();
        arrived.dedup();
        assert_eq!(arrived, sent.map(|batch| format!("{batch:?}")), "batches in the order they were owed after {ended:?}");
        Ok(())
    });
    cut.await?;
    Ok(())
}

#[derive(Debug, derive_more::Display, derive_more::Error, derive_more::From)]
enum DeliveryFailure {
    Store(zirbana_telemetry::storage::StoreError),
    Io(io::Error),
    #[display("{_0}")]
    #[error(ignore)]
    Other(Failure),
}

#[tokio::test]
async fn a_stated_destination_wins_over_the_collector_of_the_environment() -> Result<(), Failure> {
    let seen = Arc::<Mutex<Vec<(&str, String, Option<String>)>>>::default();
    let recording = |name: &'static str| {
        let seen = Arc::clone(&seen);
        Router::new().fallback(async move |request: Request| {
            let token = request.headers().get(AUTHORIZATION).and_then(|held| held.to_str().ok()).map(str::to_owned);
            seen.lock().unwrap_or_else(PoisonError::into_inner).push((name, request.uri().path().to_owned(), token));
        })
    };
    let ((stated, _stated), (inherited, _inherited)) = (served(recording("stated")).await?, served(recording("inherited")).await?);
    let variables = [
        ("OTEL_EXPORTER_OTLP_ENDPOINT", format!("{inherited}/shared")),
        ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", format!("{inherited}/own")),
        ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=a%20token".to_owned()),
    ];
    let variables = variables.map(|(name, value)| (name.into(), value.into()));
    for destinations in [over(&format!("{stated}/base"), Protocol::HttpProtobuf)?, Destinations::default()] {
        let exporter = OtlpExporter::new(&destinations, variables.clone())?;
        for batch in [note("first"), gauge(&[])] {
            assert_eq!(exporter.send(&batch).await?, Delivery::Accepted { warning: None });
        }
    }
    let token = Some("a token".to_owned());
    let expected = [("stated", "/base/v1/logs"), ("stated", "/base/v1/metrics"), ("inherited", "/own"), ("inherited", "/shared/v1/metrics")];
    assert_eq!(*seen.lock().unwrap_or_else(PoisonError::into_inner), expected.map(|(name, path)| (name, path.to_owned(), token.clone())));
    Ok(())
}

#[tokio::test]
async fn a_batch_or_reply_over_its_limit_is_named_with_the_limit() -> Result<(), Failure> {
    let (endpoint, _serving) = answering(partial(0, "retention shortened")).await?;
    let batch = note("first");
    let whole = batch.encode(Protocol::HttpProtobuf)?.len();
    let export = async |request_bytes, response_bytes| {
        let (request_bytes, response_bytes) = NonZero::new(request_bytes).zip(NonZero::new(response_bytes)).ok_or("a limit")?;
        OtlpExporter::new(&Destinations { request_bytes, response_bytes, ..over(&endpoint, Protocol::HttpProtobuf)? }, [])?.send(&batch).await.map_err(Failure::from)
    };
    let limit = async |request, response| export(request, response).await.err().and_then(|failure| failure.downcast::<DeliveryError>().ok());
    core::assert_matches!(limit(whole - 1, 9).await.as_deref(), Some(DeliveryError::RequestSize { limit }) if *limit == whole - 1);
    core::assert_matches!(limit(whole, 9).await.as_deref(), Some(error @ DeliveryError::ResponseSize { limit: 9 }) if error.refuses_batch(), "a reply too large to read is not asked for again");
    assert_eq!(export(whole, 9).await?, Delivery::Accepted { warning: None }, "the limits themselves pass");
    Ok(())
}

#[tokio::test]
async fn an_export_trusts_the_stated_authority_alone() -> Result<(), Failure> {
    let (folder, store) = history()?;
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_owned()])?;
    let authority = folder.path().join("authority.pem");
    fs_err::write(&authority, cert.pem())?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    let mut config = config.with_single_cert(vec![cert.der().clone()], PrivateKeyDer::try_from(signing_key.serialize_der())?)?;
    config.alpn_protocols = vec![b"h2".to_vec()];
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let destinations = over(&format!("https://localhost:{}", listener.local_addr()?.port()), Protocol::Grpc)?;
    let router = OtlpReceiver::new(store, Limits::default()).router();
    let _serving = JoinSet::from_iter([axum::serve(Secured(listener, TlsAcceptor::from(Arc::new(config))), router).into_future()]);
    let short = ("OTEL_EXPORTER_OTLP_TIMEOUT".into(), "900".into());
    let refused = OtlpExporter::new(&destinations, [short])?.send(&note("first")).await.err().ok_or("an unknown authority is trusted")?;
    let causes = iter::successors(Some(&refused as &(dyn Error + 'static)), |&cause| cause.source()).map(ToString::to_string).collect::<Vec<_>>();
    assert!(causes.iter().any(|cause| cause.contains(&rustls::Error::from(rustls::CertificateError::UnknownIssuer).to_string())), "{causes:?}");
    let trusted = ("OTEL_EXPORTER_OTLP_CERTIFICATE".into(), authority.into_os_string());
    assert_eq!(OtlpExporter::new(&destinations, [trusted])?.send(&note("first")).await?, Delivery::Accepted { warning: None });
    Ok(())
}
