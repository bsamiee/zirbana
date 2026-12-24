use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::sync::Arc;

use axum::serve::Listener;
use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use prost::Message;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use reqwest::StatusCode;
use tempfile::TempDir;
use tiny_http::{Method, Response, Server};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use tokio_rustls::server::TlsStream;
use tonic::{Code, Status};
use tonic_types::{ErrorDetails, StatusExt};
use zirbana_telemetry::export::{Delivery, DeliveryError, Destination, Destinations};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, Protocol, TelemetryStore};

use crate::fixtures::{DEADLINE, PROTOBUF, gauge, header, media, request_header};

// --- [FIXTURES] ------------------------------------------------------------------------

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

async fn exported(store: &TelemetryStore, endpoint: String, variables: &[(&str, &str)]) -> Result<Result<Delivery, DeliveryError>, Box<dyn Error>> {
    let destinations = Destinations { timeout: DEADLINE, ..Destination { endpoint: endpoint.parse()?, protocol: Some(Protocol::Grpc) }.into() };
    let exporter = OtlpExporter::new(&destinations, variables.iter().map(|&(name, value)| (name.into(), value.into())))?;
    let delivered = exporter.send(&Batch::Metrics(gauge("cart", [(1_000_000_000, 5)]))).await;
    let held = store.batches(&Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, Timestamp::now()).await?;
    assert_eq!(held.records.len(), usize::from(delivered.is_ok()), "{delivered:?}");
    Ok(delivered)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn exporter_preserves_the_request_and_distinguishes_collector_receipts() -> Result<(), Box<dyn Error>> {
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let endpoint = format!("http://{}/api/v1/otlp", server.server_addr()).parse()?;
    let request = gauge("cart", [(11_250_000_000, 23), (19_500_000_000, 41)]);
    let batch = Batch::Metrics(request.clone());
    let partial = |rejected_data_points, error_message: &str| {
        ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points, error_message: error_message.to_owned() }) }.encode_to_vec()
    };
    let replies = [
        Response::from_data(Vec::new()).with_status_code(429).with_header(header("Retry-After", "0")?),
        Response::from_data(Vec::new()),
        Response::from_data(b"upstream unavailable".to_vec()),
        Response::from_data(partial(0, "retention shortened")).with_header(media(PROTOBUF)?),
        Response::from_data(partial(1, "series limit")).with_header(media(PROTOBUF)?),
        Response::from_data(partial(3, "inconsistent receipt")).with_header(media(PROTOBUF)?),
        Response::from_data(Vec::new()).with_status_code(503).with_header(header("Retry-After", "60")?),
    ];
    let peer = tokio::task::spawn_blocking(move || {
        replies
            .into_iter()
            .map(|reply| {
                let mut exchange = server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing OTLP export"))?;
                let mut body = Vec::new();
                exchange.as_reader().read_to_end(&mut body)?;
                let sent = (exchange.method().clone(), exchange.url().to_owned(), request_header(&exchange, "Content-Type"), ExportMetricsServiceRequest::decode(body.as_slice()));
                exchange.respond(reply)?;
                Ok::<_, io::Error>(sent)
            })
            .collect::<Result<Vec<_>, _>>()
    });
    let collector = OtlpExporter::new(&Destinations { timeout: DEADLINE, ..Destination { endpoint, protocol: Some(Protocol::HttpProtobuf) }.into() }, [])?;
    let accepted = collector.send(&batch).await;
    let untyped = collector.send(&batch).await;
    let warning = collector.send(&batch).await;
    let rejected = collector.send(&batch).await;
    let impossible = collector.send(&batch).await;
    let unavailable = collector.send(&batch).await;
    let sent = peer.await??.into_iter().map(|(method, path, media, body)| Ok((method, path, media, body?))).collect::<Result<Vec<_>, prost::DecodeError>>()?;
    assert_eq!(sent, vec![(Method::Post, "/api/v1/otlp/v1/metrics".to_owned(), Some(PROTOBUF.to_owned()), request); 7]);
    assert_eq!(
        (accepted?, warning?, rejected?),
        (Delivery::Accepted { warning: None }, Delivery::Accepted { warning: Some("retention shortened".to_owned()) }, Delivery::Rejected { records: 1, reason: "series limit".to_owned() },),
    );
    assert_matches!(untyped, Err(DeliveryError::Response(_)));
    assert_matches!(impossible, Err(DeliveryError::Response(_)));
    assert_matches!(unavailable, Err(DeliveryError::Status { status: StatusCode::SERVICE_UNAVAILABLE, retry_after: Some(value), message: None }) if value == Duration::from_secs(60));
    Ok(())
}

#[tokio::test]
async fn a_stated_destination_wins_over_the_collector_of_the_environment() -> Result<(), Box<dyn Error>> {
    let [stated, inherited] = [(); 2].map(|()| Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other));
    let (stated, inherited) = (stated?, inherited?);
    let environment = format!("http://{}", inherited.server_addr());
    let variables = [("OTEL_EXPORTER_OTLP_ENDPOINT", environment.as_str()), ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", environment.as_str()), ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=token")];
    let variables = variables.map(|(name, value)| (name.into(), value.into()));
    let configured = Destinations::from(Destination { endpoint: format!("http://{}", stated.server_addr()).parse()?, protocol: None });
    let batch = Batch::Metrics(gauge("cart", [(1, 5)]));
    for (destinations, receiver, path) in [(configured, stated, "/v1/metrics"), (Destinations::default(), inherited, "/")] {
        let peer = tokio::task::spawn_blocking(move || {
            let exchange = receiver.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("the export went to another collector"))?;
            let sent = (exchange.url().to_owned(), request_header(&exchange, "Authorization"));
            exchange.respond(Response::empty(200))?;
            Ok::<_, io::Error>(sent)
        });
        let delivered = OtlpExporter::new(&destinations, variables.clone())?.send(&batch).await;
        assert_eq!(peer.await??, (path.to_owned(), Some("token".to_owned())));
        assert_eq!(delivered?, Delivery::Accepted { warning: None });
    }
    Ok(())
}

#[tokio::test]
async fn an_export_past_a_stated_limit_is_refused_before_it_is_sent_or_read() -> Result<(), Box<dyn Error>> {
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let destination = Destination { endpoint: format!("http://{}", server.server_addr()).parse()?, protocol: None };
    let batch = Batch::Metrics(gauge("cart", [(1, 5)]));
    let whole = NonZero::new(batch.encode(Protocol::HttpProtobuf)?.len()).ok_or("an encoded batch")?;
    let reply = ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points: 0, error_message: "retention shortened".to_owned() }) }.encode_to_vec();
    let read = NonZero::new(reply.len()).ok_or("an encoded reply")?;
    let less = |bytes: NonZero<usize>| NonZero::new(bytes.get() - 1).ok_or("more than one byte");
    let peer = tokio::task::spawn_blocking(move || {
        [(); 2].map(|()| server.recv_timeout(DEADLINE)?.ok_or_else(|| io::Error::other("missing OTLP export"))?.respond(Response::from_data(reply.clone()).with_header(media(PROTOBUF)?)))
    });
    let export = async |request, response| {
        let destinations = Destinations { request_bytes: request, response_bytes: response, timeout: DEADLINE, ..destination.clone().into() };
        OtlpExporter::new(&destinations, [])?.send(&batch).await
    };
    let oversized = export(less(whole)?, read).await;
    let accepted = export(whole, read).await;
    let unread = export(whole, less(read)?).await;
    for answered in peer.await? {
        answered?;
    }
    assert_matches!(oversized, Err(DeliveryError::RequestSize { limit }) if limit == whole.get() - 1);
    assert_matches!(accepted, Ok(Delivery::Accepted { warning: Some(_) }));
    assert_matches!(unread, Err(DeliveryError::ResponseSize { limit }) if limit == read.get() - 1);
    Ok(())
}

#[test]
fn a_batch_is_refused_unless_its_receiver_can_take_it_later() {
    let limited = Status::with_error_details(Code::ResourceExhausted, "quota", ErrorDetails::with_retry_info(Some(DEADLINE)));
    let answers =
        [(Status::new(Code::InvalidArgument, "malformed"), true), (Status::new(Code::ResourceExhausted, "too large"), true), (limited, false), (Status::new(Code::Unavailable, "busy"), false)];
    for (status, is_refused) in answers {
        assert_eq!(DeliveryError::from(status.clone()).refuses_batch(), is_refused, "{status}");
    }
}

#[tokio::test]
async fn grpc_exports_reach_a_receiver_with_and_without_compression() -> Result<(), Box<dyn Error>> {
    for variables in [&[][..], &[("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip")]] {
        let directory = TempDir::new()?;
        let store = TelemetryStore::new(&directory.path().join("events.sqlite"));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let receiver = OtlpReceiver::new(store.clone(), Limits::default());
        let _serving = JoinSet::from_iter([receiver.serve(listener, pending())]);
        assert_matches!(exported(&store, endpoint, variables).await?, Ok(Delivery::Accepted { warning: None }));
    }
    Ok(())
}

#[tokio::test]
async fn grpc_exports_trust_the_stated_authority_alone() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_owned()])?;
    let authority = directory.path().join("authority.pem");
    fs_err::write(&authority, cert.pem())?;
    let provider = Arc::new(aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_no_client_auth();
    let mut config = config.with_single_cert(vec![cert.der().clone()], PrivateKeyDer::try_from(signing_key.serialize_der())?)?;
    config.alpn_protocols = vec![b"h2".to_vec()];
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("https://localhost:{}", listener.local_addr()?.port());
    let store = TelemetryStore::new(&directory.path().join("events.sqlite"));
    let router = OtlpReceiver::new(store.clone(), Limits::default()).router();
    let _serving = JoinSet::from_iter([axum::serve(Secured(listener, TlsAcceptor::from(Arc::new(config))), router).into_future()]);
    let short = [("OTEL_EXPORTER_OTLP_TIMEOUT", "300")];
    assert_matches!(exported(&store, endpoint.clone(), &short).await?, Err(DeliveryError::Grpc(_) | DeliveryError::Deadline(_)));
    let trusted = [("OTEL_EXPORTER_OTLP_CERTIFICATE", authority.to_str().ok_or("a UTF-8 path")?)];
    assert_matches!(exported(&store, endpoint, &trusted).await?, Ok(Delivery::Accepted { warning: None }));
    Ok(())
}

#[tokio::test]
async fn an_unreachable_grpc_receiver_is_retried_until_its_deadline() -> Result<(), Box<dyn Error>> {
    let destinations = Destinations { timeout: Duration::from_millis(300), ..Destination { endpoint: "http://127.0.0.1:1".parse()?, protocol: Some(Protocol::Grpc) }.into() };
    let failed = OtlpExporter::new(&destinations, [])?.send(&Batch::Metrics(gauge("cart", [(1, 5)]))).await;
    assert_matches!(failed, Err(DeliveryError::Grpc(status)) if status.code() == Code::Unavailable);
    Ok(())
}
