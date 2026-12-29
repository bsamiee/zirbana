use core::{error::Error, iter, net::SocketAddr, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::{sync::Arc, sync::nonpoison::Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::serve::Listener;
use flate2::{Compression, read::ZlibEncoder};
use futures::{StreamExt, stream};
use jiff::{Timestamp, fmt::rfc2822::DateTimePrinter};
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceResponse};
use prost::Message;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rstest::rstest;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tokio::net::{TcpListener, TcpStream};
use tokio::{sync::Barrier, task::JoinSet, time::sleep};
use tokio_rustls::{TlsAcceptor, rustls, rustls::ServerConfig, rustls::crypto::aws_lc_rs, rustls::pki_types::PrivateKeyDer, server::TlsStream};
use tonic::codec::{CompressionEncoding, EncodeBody, SingleMessageCompressionOverride};
use tonic::{Code, Status};
use tonic_prost::ProstEncoder;
use tonic_types::{ErrorDetails, StatusExt};
use zirbana_faults::{Fault, sweep, wire::served};
use zirbana_telemetry::export::{Delivery, DeliveryError, Destination, Destinations};
use zirbana_telemetry::storage::BatchFilter;
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, Protocol, Signal, receive::Limits};

use crate::fixtures::{Failure, PROTOBUF, at, destinations, everything, exporter, gauge, line, logs, temporary_store};

// --- [TYPES] ---------------------------------------------------------------------------

struct TlsListener(TcpListener, TlsAcceptor);

impl Listener for TlsListener {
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

#[derive(Debug, Clone, Copy)]
enum Outcome {
    Accepted { warnings: usize },
    Refused { records: u64 },
    Waiting,
    Throttled,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const LATER: Duration = Duration::from_mins(1);

fn note(text: &str) -> Batch { logs(&[], vec![line(1, text), line(2, text)]) }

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

async fn answering(first: Response) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let answer = async |State(held): State<Arc<(Mutex<Vec<Response>>, Barrier)>>, uri: Uri| {
        let (is_metrics, (answers, both)) = (uri.path().contains("metrics"), &*held);
        let planned = if is_metrics { None } else { answers.lock().pop() };
        if is_metrics || planned.is_some() {
            both.wait().await;
        }
        planned.unwrap_or_else(|| Status::new(Code::Ok, "").into_http())
    };
    served(Router::new().fallback(answer).with_state(Arc::new((Mutex::new(vec![first]), Barrier::new(2))))).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::accepted(Protocol::HttpProtobuf, http(StatusCode::OK), Outcome::Accepted { warnings: 0 })]
#[case::accepted_with_a_warning(Protocol::HttpProtobuf, partial(0, "retention shortened"), Outcome::Accepted { warnings: 1 })]
#[case::accepted_in_part(Protocol::HttpProtobuf, partial(3, "series limit"), Outcome::Refused { records: 3 })]
#[case::invalid_count(Protocol::HttpProtobuf, partial(-1, "invalid"), Outcome::Waiting)]
#[case::broken_off_and_sent_again(Protocol::HttpProtobuf, broken_off(), Outcome::Accepted { warnings: 0 })]
#[case::reply_over_the_limit(Protocol::HttpProtobuf, partial(0, &"x".repeat(4 << 20)), Outcome::Refused { records: 2 })]
#[case::page_of_a_proxy(Protocol::HttpProtobuf, "welcome".into_response(), Outcome::Waiting)]
#[case::malformed(Protocol::HttpProtobuf, http(StatusCode::BAD_REQUEST), Outcome::Refused { records: 2 })]
#[case::too_large(Protocol::HttpProtobuf, http(StatusCode::PAYLOAD_TOO_LARGE), Outcome::Refused { records: 2 })]
#[case::failed_for_good(Protocol::HttpProtobuf, http(StatusCode::INTERNAL_SERVER_ERROR), Outcome::Refused { records: 2 })]
#[case::credentials(Protocol::HttpProtobuf, http(StatusCode::UNAUTHORIZED), Outcome::Refused { records: 2 })]
#[case::path(Protocol::HttpProtobuf, http(StatusCode::NOT_FOUND), Outcome::Refused { records: 2 })]
#[case::throttled(Protocol::HttpProtobuf, http(StatusCode::TOO_MANY_REQUESTS), Outcome::Throttled)]
#[case::overloaded_and_sent_again(Protocol::HttpProtobuf, StatusCode::SERVICE_UNAVAILABLE.into_response(), Outcome::Accepted { warnings: 0 })]
#[case::overloaded_until_a_date(Protocol::HttpProtobuf, overloaded_until(Timestamp::now() + LATER), Outcome::Throttled)]
#[case::grpc_accepted_in_part_and_packed(Protocol::Grpc, grpc_partial(1, "series limit"), Outcome::Refused { records: 1 })]
#[case::grpc_malformed(Protocol::Grpc, Status::invalid_argument("answered").into_http(), Outcome::Refused { records: 2 })]
#[case::grpc_too_large(Protocol::Grpc, Status::resource_exhausted("answered").into_http(), Outcome::Refused { records: 2 })]
#[case::grpc_too_large_for_tonic(Protocol::Grpc, Status::out_of_range("Error, decoded message length too large: found 9 bytes, the limit is: 4 bytes").into_http(), Outcome::Refused { records: 2 })]
#[case::grpc_failed_for_good(Protocol::Grpc, Status::internal("answered").into_http(), Outcome::Refused { records: 2 })]
#[case::grpc_overloaded_and_sent_again(Protocol::Grpc, Status::unavailable("answered").into_http(), Outcome::Accepted { warnings: 0 })]
#[case::grpc_page_of_a_proxy(Protocol::Grpc, "welcome".into_response(), Outcome::Waiting)]
#[case::grpc_throttled(Protocol::Grpc, Status::with_error_details(Code::ResourceExhausted, "quota", ErrorDetails::with_retry_info(Some(LATER))).into_http(), Outcome::Throttled)]
#[case::grpc_credentials(Protocol::Grpc, Status::unauthenticated("answered").into_http(), Outcome::Refused { records: 2 })]
#[tokio::test]
async fn an_answer_settles_a_batch_or_holds_back_its_signal_alone(#[case] protocol: Protocol, #[case] answer: Response, #[case] expected: Outcome) -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    for batch in [note("first"), note("second"), gauge(&[])] {
        store.record(&batch, at(9), None, &["collector"]).await?;
    }
    let (endpoint, _serving) = answering(answer).await?;
    let exporter = exporter(&endpoint, protocol, &[])?;
    let runs = [store.deliver(&exporter, "collector", at(9)).await?, store.deliver(&exporter, "collector", at(10)).await?, store.deliver(&exporter, "collector", at(10) + LATER).await?];
    let seen = runs.each_ref().map(|run| (run.accepted, run.warnings.len(), run.refused.iter().map(|batch| batch.records).collect::<Vec<_>>(), run.pending));
    let expected = match expected {
        Outcome::Accepted { warnings } => [(3, warnings, vec![], 0), (0, 0, vec![], 0), (0, 0, vec![], 0)],
        Outcome::Refused { records } => [(2, 0, vec![records], 0), (0, 0, vec![], 0), (0, 0, vec![], 0)],
        Outcome::Waiting => [(1, 0, vec![], 2), (2, 0, vec![], 0), (0, 0, vec![], 0)],
        Outcome::Throttled => [(1, 0, vec![], 2), (0, 0, vec![], 2), (2, 0, vec![], 0)],
    };
    assert_eq!(seen, expected, "accepted, warnings, refused records and pending at each attempt: {runs:?}");
    Ok(())
}

#[tokio::test]
async fn a_receiver_answer_after_expiry_does_not_settle_a_displaced_delivery() -> Result<(), Failure> {
    let (_folder, store) = temporary_store()?;
    store.record(&note("first"), at(9), None, &["collector"]).await?;
    let expire = async |State(history): State<zirbana_telemetry::TelemetryStore>| history.expire(at(9) + Duration::from_hours(8 * 24)).await.map_err(|error| error.to_string());
    let (endpoint, _serving) = served(Router::new().fallback(expire).with_state(store.clone())).await?;
    let report = store.deliver(&exporter(&endpoint, Protocol::HttpProtobuf, &[])?, "collector", at(9)).await?;
    assert_eq!((report.accepted, report.failures.len(), report.pending), (1, 1, 0));
    assert!(!report.is_complete());
    Ok(())
}

#[tokio::test]
async fn a_batch_is_passed_on_as_it_is_stored() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    store.record(&note("first"), at(9), None, &["collector"]).await?;
    let field_of_a_later_release = [15 << 3, 1];
    let stored = [note("first").encode(Protocol::HttpProtobuf)?.as_slice(), &field_of_a_later_release].concat();
    let mut packed = Vec::new();
    ZlibEncoder::new(stored.as_slice(), Compression::default()).read_to_end(&mut packed)?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::query("UPDATE telemetry_batch SET payload = ?").bind(packed).execute(&mut file).await?;
    let arrived = Arc::<Mutex<Vec<Bytes>>>::default();
    let answer = async |State(taken): State<Arc<Mutex<Vec<Bytes>>>>, body: Bytes| taken.lock().push(body);
    let (endpoint, _serving) = served(Router::new().fallback(answer).with_state(Arc::clone(&arrived))).await?;
    let export = store.deliver(&exporter(&endpoint, Protocol::HttpProtobuf, &[])?, "collector", at(9)).await?;
    assert_eq!((export.accepted, arrived.lock().as_slice()), (1, [Bytes::from(stored)].as_slice()), "a batch that is read into messages loses the field");
    Ok(())
}

#[tokio::test]
async fn a_refused_batch_is_named_with_its_reason_though_the_store_fails_after_it() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    for batch in [note("first"), gauge(&[])] {
        store.record(&batch, at(9), None, &["collector"]).await?;
    }
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("history.sqlite"))).await?;
    sqlx::raw_sql("CREATE TRIGGER failing BEFORE UPDATE OF outcome ON telemetry_delivery BEGIN SELECT RAISE(ABORT, 'disk full'); END").execute(&mut file).await?;
    let (endpoint, _serving) = served(Router::new().fallback(async || (StatusCode::BAD_REQUEST, "page ".repeat(100_000)))).await?;
    let export = store.deliver(&exporter(&endpoint, Protocol::HttpProtobuf, &[])?, "collector", at(9)).await?;
    assert!(export.refused.iter().all(|batch| batch.reason.contains("page page") && batch.reason.len() < 65_536), "{:?}", export.refused);
    assert_eq!((export.refused.len(), export.failures.len(), export.pending), (2, 2, 2), "both are named, and both are asked again");
    Ok(())
}

#[rstest]
#[case::of_the_client(&["OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE", "OTEL_EXPORTER_OTLP_CLIENT_KEY"])]
#[case::of_an_authority(&["OTEL_EXPORTER_OTLP_CERTIFICATE"])]
fn a_file_that_is_no_certificate_is_named_by_its_variable(#[case] variables: &[&str]) -> Result<(), Failure> {
    let (folder, _store) = temporary_store()?;
    let file = folder.path().join("client.pem");
    fs_err::write(&file, "no certificate")?;
    let refused = OtlpExporter::new(&Destinations::default(), variables.iter().map(|name| (name.into(), file.clone().into()))).err();
    core::assert_matches!(refused, Some(DeliveryError::Setting { name, .. }) if variables.first() == Some(&name.as_str()));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_delivery_cut_at_any_request_loses_no_batch(#[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Failure> {
    let cut = sweep(fault, 4, async |line| -> Result<(), Failure> {
        let ((_near, store), (_far, collected)) = (temporary_store()?, temporary_store()?);
        let sent = ["first", "second", "third"].map(note);
        for batch in &sent {
            store.record(batch, at(9), None, &["collector"]).await?;
        }
        let receiver = OtlpReceiver::new(collected.clone(), Limits::default(), []);
        let (sound, _sound) = served(receiver.clone().router()).await?;
        let wire = Arc::clone(line);
        let cutting = from_fn(move |request: Request, next: Next| {
            let wire = Arc::clone(&wire);
            async move { wire.call(async { Ok(next.run(request).await) }, || http(StatusCode::SERVICE_UNAVAILABLE)).await.unwrap_or_else(|lost| lost) }
        });
        let (torn, _torn) = served(receiver.router().layer(cutting)).await?;
        let ended = line.until_killed(store.deliver(&exporter(&torn, Protocol::HttpProtobuf, &[])?, "collector", at(9))).await;
        let whole = exporter(&sound, Protocol::HttpProtobuf, &[])?;
        store.deliver(&whole, "collector", at(10) + LATER).await?;
        assert_eq!(store.deliver(&whole, "collector", at(10) + LATER).await?.accepted, 0, "a settled batch is not sent again");
        let held = collected.read(&everything(BatchFilter::default()), Timestamp::now()).await?.records;
        let mut arrived = held.iter().rev().map(|stored| format!("{:?}", stored.batch)).collect::<Vec<_>>();
        arrived.dedup();
        assert_eq!(arrived, sent.map(|batch| format!("{batch:?}")), "batches in the order they were owed after {ended:?}");
        Ok(())
    });
    cut.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_stated_destination_wins_over_the_collector_of_the_environment() -> Result<(), Failure> {
    let seen = Arc::<Mutex<Vec<(&str, String, Option<String>)>>>::default();
    let recording = |name: &'static str| {
        let seen = Arc::clone(&seen);
        Router::new().fallback(async move |request: Request| {
            let token = request.headers().get(AUTHORIZATION).and_then(|held| held.to_str().ok()).map(str::to_owned);
            seen.lock().push((name, request.uri().path().to_owned(), token));
        })
    };
    let ((stated, _stated), (inherited, _inherited)) = (served(recording("stated")).await?, served(recording("inherited")).await?);
    let variables = [
        ("OTEL_EXPORTER_OTLP_ENDPOINT", format!("{inherited}/shared")),
        ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", format!("{inherited}/own")),
        ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=a%20token".to_owned()),
    ];
    let variables = variables.map(|(name, value)| (name.into(), value.into()));
    let own = Destination { endpoint: format!("{stated}/logs/").parse()?, protocol: None };
    let of_logs = Destinations { signals: BTreeMap::from([(Signal::Logs, own)]), ..Destinations::default() };
    for destinations in [destinations(&format!("{stated}/base"), Protocol::HttpProtobuf)?, of_logs, Destinations::default()] {
        let exporter = OtlpExporter::new(&destinations, variables.clone())?;
        for batch in [note("first"), gauge(&[])] {
            assert_eq!(exporter.send(&batch).await?, Delivery::Accepted { warning: None });
        }
    }
    let token = Some("a token".to_owned());
    let expected = [("stated", "/base/v1/logs"), ("stated", "/base/v1/metrics"), ("stated", "/logs/"), ("inherited", "/shared/v1/metrics"), ("inherited", "/own"), ("inherited", "/shared/v1/metrics")];
    assert_eq!(*seen.lock(), expected.map(|(name, path)| (name, path.to_owned(), token.clone())));
    Ok(())
}

#[rstest]
#[case::reserved("Basic a,b=c;d%20\"\\ e\tf")]
#[case::beyond_ascii("café")]
#[tokio::test]
async fn a_declared_header_reaches_an_app_through_its_variables_and_stays_out_of_debug_output(#[case] token: &str) -> Result<(), Failure> {
    let seen = Arc::<Mutex<Vec<HeaderValue>>>::default();
    let recording = async |State(sent): State<Arc<Mutex<Vec<HeaderValue>>>>, headers: HeaderMap| sent.lock().extend(headers.get(AUTHORIZATION).cloned());
    let (endpoint, _serving) = served(Router::new().fallback(recording).with_state(Arc::clone(&seen))).await?;
    let mut secret = HeaderValue::from_bytes(token.as_bytes())?;
    secret.set_sensitive(true);
    let declared = Destinations { headers: HeaderMap::from_iter([(AUTHORIZATION, secret.clone())]), ..destinations(&endpoint, Protocol::HttpProtobuf)? };
    let variables = declared.variables().map(|(name, value)| (name.into(), value.into()));
    assert_eq!(OtlpExporter::new(&Destinations::default(), variables)?.send(&note("first")).await?, Delivery::Accepted { warning: None });
    assert_eq!(*seen.lock(), [secret]);
    assert!(format!("{declared:?}").contains(r#"{"authorization": Sensitive}"#), "{declared:?}");
    Ok(())
}

#[tokio::test]
async fn a_limit_holds_to_the_byte_and_is_named() -> Result<(), Failure> {
    let (batch, warning) = (note("first"), "retention shortened");
    let [whole, reply] = [batch.encode(Protocol::HttpProtobuf)?.len(), receipt(0, warning).encoded_len()];
    let (endpoint, _serving) = served(Router::new().fallback(async move || partial(0, warning))).await?;
    let sent = async |request, response| {
        let (request_bytes, response_bytes) = NonZero::new(request).zip(NonZero::new(response)).ok_or("a limit")?;
        Ok::<_, Failure>(OtlpExporter::new(&Destinations { request_bytes, response_bytes, ..destinations(&endpoint, Protocol::HttpProtobuf)? }, [])?.send(&batch).await)
    };
    core::assert_matches!(sent(whole - 1, reply).await?, Err(DeliveryError::RequestSize { limit }) if limit == whole - 1);
    core::assert_matches!(sent(whole, reply - 1).await?, Err(DeliveryError::ResponseSize { limit }) if limit == reply - 1);
    assert_eq!(sent(whole, reply).await??, Delivery::Accepted { warning: Some(warning.to_owned()) });
    Ok(())
}

#[tokio::test]
async fn an_export_trusts_the_stated_authority_alone() -> Result<(), Failure> {
    let (folder, store) = temporary_store()?;
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_owned()])?;
    let authority = folder.path().join("authority.pem");
    fs_err::write(&authority, cert.pem())?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    let mut config = config.with_single_cert(vec![cert.der().clone()], PrivateKeyDer::try_from(signing_key.serialize_der())?)?;
    config.alpn_protocols = vec![b"h2".to_vec()];
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let destinations = destinations(&format!("https://localhost:{}", listener.local_addr()?.port()), Protocol::Grpc)?;
    let router = OtlpReceiver::new(store, Limits::default(), []).router();
    let _serving = JoinSet::from_iter([axum::serve(TlsListener(listener, TlsAcceptor::from(Arc::new(config))), router).into_future()]);
    let short = ("OTEL_EXPORTER_OTLP_TIMEOUT".into(), "900".into());
    let refused = OtlpExporter::new(&destinations, [short])?.send(&note("first")).await.err().ok_or("an unknown authority is trusted")?;
    let causes = iter::successors(Some(&refused as &(dyn Error + 'static)), |&cause| cause.source()).map(ToString::to_string).collect::<Vec<_>>();
    assert!(causes.iter().any(|cause| cause.contains(&rustls::Error::from(rustls::CertificateError::UnknownIssuer).to_string())), "{causes:?}");
    let trusted = ("OTEL_EXPORTER_OTLP_CERTIFICATE".into(), authority.into_os_string());
    assert_eq!(OtlpExporter::new(&destinations, [trusted])?.send(&note("first")).await?, Delivery::Accepted { warning: None });
    Ok(())
}
