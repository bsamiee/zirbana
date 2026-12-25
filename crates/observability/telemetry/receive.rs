use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, future, mem};
use std::error::Report;
use std::io::{self, Read};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{self, Path, Request, State};
use axum::http::header::{ACCEPT, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::Listener;
use flate2::bufread::MultiGzDecoder;
use futures::{TryStreamExt, stream};
use http_body_util::{BodyExt, Collected, LengthLimitError, Limited};
use jiff::Timestamp;
use negotiator::preferred_media_types;
use prometheus_client::encoding::{prometheus_text, text};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::{Registry, Unit};
use prost::bytes::Bytes;
use serde_json::json;
use strum::VariantArray;
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;
use tokio::time::error::Elapsed;
use tokio::time::{Instant, timeout};
use tonic::codec::{CompressionEncoding, EncodeBody, SingleMessageCompressionOverride, Streaming};
use tonic::service::Routes;
use tonic::transport::Server;
use tonic::{Code, Status};
use tonic_prost::ProstEncoder;
use tonic_types::{BadRequest, StatusExt};

use crate::http::EncodedMessage;
use crate::signals::{Batch, Protocol, Signal, read};
use crate::storage::{Query, QueryKind, QueryResult, StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub body_bytes: NonZero<u32> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub requests: NonZero<u16> = const { NonZero::new(8).unwrap() },
    pub timeout: Duration = Duration::from_secs(10),
}

impl Limits {
    fn remaining(&self, started: Instant) -> Duration { self.timeout.saturating_sub(started.elapsed()) }
}

#[derive(Debug, Clone)]
pub struct OtlpReceiver(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    store: TelemetryStore,
    limits: Limits,
    exports: Arc<Semaphore>,
    queries: Semaphore,
    registry: Registry,
    accepted: Family<[(&'static str, &'static str); 1], Counter>,
    refused: Family<[(&'static str, &'static str); 2], Counter>,
    waiting: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
    duration: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
}

#[derive(Debug, thiserror::Error, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
enum Refusal {
    #[error("Expected OTLP in protobuf or JSON, plain or packed with gzip")]
    Format,
    #[error("{0}")]
    Content(String),
    #[error("Expected at most {limit} bytes, packed and unpacked")]
    Size { limit: NonZero<u32> },
    #[error("Telemetry receiver is busy")]
    Capacity,
    #[error("Request ended before its body")]
    Interrupted,
    #[error("Timed out receiving and storing OTLP telemetry")]
    Time(#[from] Elapsed),
    #[error("Could not store OTLP telemetry")]
    Storage,
}

impl Refusal {
    const fn codes(&self) -> (Code, StatusCode) {
        match self {
            Self::Format => (Code::Unimplemented, StatusCode::UNSUPPORTED_MEDIA_TYPE),
            Self::Content(_) => (Code::InvalidArgument, StatusCode::BAD_REQUEST),
            Self::Size { .. } => (Code::ResourceExhausted, StatusCode::PAYLOAD_TOO_LARGE),
            Self::Capacity | Self::Interrupted | Self::Time(_) | Self::Storage => (Code::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    fn malformed(error: impl fmt::Display) -> Self {
        let mut problem = error.to_string();
        problem.truncate(problem.floor_char_boundary(4096));
        Self::Content(problem)
    }

    fn unstored(error: impl Error) -> Self {
        tracing::error!(error = %Report::new(error), "Could not store OTLP telemetry");
        Self::Storage
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpReceiver {
    #[must_use]
    pub fn new(store: TelemetryStore, limits: Limits) -> Self {
        let [exports, queries] = [(); 2].map(|()| Semaphore::new(NonZero::<usize>::from(limits.requests).get()));
        let (accepted, refused) = <(Family<_, _>, Family<_, _>)>::default();
        let [waiting, duration] = [(); 2].map(|()| Family::<_, _, fn() -> _>::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16))));
        let mut registry = Registry::with_prefix("otlp_receiver");
        registry.register("accepted_records", "Metric points, log records or spans accepted into storage", accepted.clone());
        registry.register("refused_batches", "Batches refused before storage, by reason", refused.clone());
        registry.register_with_unit("wait", "Time a batch waited for its turn", Unit::Seconds, waiting.clone());
        registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, duration.clone());
        Self(Arc::new(Shared { store, limits, exports: Arc::new(exports), queries, registry, accepted, refused, waiting, duration }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        let receiver = Arc::clone(&self.0);
        let (requests, within) = (NonZero::<u32>::from(receiver.limits.requests).get(), receiver.limits.timeout);
        let connections = stream::unfold(listener, async |mut open: TcpListener| {
            let (connection, _) = Listener::accept(&mut open).await;
            Some((Ok::<_, !>(connection), open))
        });
        let server = Server::builder().accept_http1(true).max_concurrent_streams(requests).initial_connection_window_size(i32::MAX.cast_unsigned()).http2_keepalive_interval(Some(within));
        server.serve_with_incoming_shutdown(Routes::from(self.router()), connections, shutdown).await.map_err(io::Error::other)?;
        receiver.exports.acquire_many(requests).await.map(drop).map_err(io::Error::other)
    }

    pub fn router(self) -> Router {
        let routes = Signal::VARIANTS.iter().fold(Router::new(), |routes, &signal| {
            let handler = move |receiver, request| receive(receiver, signal, request);
            routes.route(&format!("/v1/{signal}"), post(handler)).route(signal.grpc_path(), post(handler))
        });
        #[cfg(feature = "viewer")]
        let routes = routes.route("/", get(async || axum::response::Html(include_str!("viewer.html"))));
        routes.route("/metrics", get(exposition)).route("/query/{kind}", get(run_query)).with_state(self.0)
    }
}

// --- [QUERIES]

async fn exposition(State(receiver): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";
    let accepted = headers.get_all(ACCEPT).iter().filter_map(|header| header.to_str().ok()).collect::<Vec<_>>().join(",");
    let offered = [prometheus_text::CONTENT_TYPE, OPENMETRICS];
    let (content_type, encode): (_, fn(&mut String, &Registry) -> fmt::Result) = match preferred_media_types(Some(&accepted), Some(&offered)).first().map(String::as_str) {
        Some(OPENMETRICS) => (OPENMETRICS, text::encode),
        _ => (prometheus_text::CONTENT_TYPE, prometheus_text::encode),
    };
    let mut body = String::new();
    let status = encode(&mut body, &receiver.registry).map_or(StatusCode::INTERNAL_SERVER_ERROR, |()| StatusCode::OK);
    (status, [(CONTENT_TYPE, content_type), (VARY, "Accept")], body).into_response()
}

async fn run_query(State(receiver): State<Arc<Shared>>, Path(kind): Path<QueryKind>, extract::Query(query): extract::Query<Query>) -> Result<axum::Json<QueryResult>, (StatusCode, String)> {
    let search = async {
        let _slot = receiver.queries.acquire().await;
        receiver.store.search(kind, &query, Timestamp::now()).await
    };
    let found = timeout(receiver.limits.timeout, search).await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "The query did not finish in time. Narrow its period or filters".to_owned()))?;
    found.map(axum::Json).map_err(|error| {
        let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
        (status, Report::new(&error).to_string())
    })
}

// --- [INGESTION]

async fn receive(State(receiver): State<Arc<Shared>>, signal: Signal, request: Request) -> Response {
    let (started, (head, mut body)) = (Instant::now(), request.into_parts());
    let is_grpc = head.uri.path() == signal.grpc_path();
    let encoding = head.headers.get(CONTENT_TYPE).and_then(|media| Protocol::from_content_type(media.to_str().ok()?));
    let protocol = encoding.filter(|encoding| (*encoding == Protocol::Grpc) == is_grpc);
    let outcome = receiver.ingest(started, signal, protocol, &head.headers, &mut body).await;
    let label = ("signal", signal.into());
    match &outcome {
        Ok(()) => receiver.duration.get_or_create(&[label]).observe(started.elapsed().as_secs_f64()),
        Err(refusal) => {
            receiver.refused.get_or_create(&[label, ("reason", refusal.into())]).inc();
            let unread = body.into_data_stream().try_for_each(|_| future::ready(Ok(())));
            drop(timeout(receiver.limits.remaining(started), unread).await);
        }
    }
    answer(protocol.unwrap_or_default(), outcome)
}

impl Shared {
    async fn ingest(self: &Arc<Self>, started: Instant, signal: Signal, protocol: Option<Protocol>, headers: &HeaderMap, body: &mut Body) -> Result<(), Refusal> {
        let (limits, label) = (self.limits, [("signal", signal.into())]);
        let protocol = protocol.ok_or(Refusal::Format)?;
        let coding = match headers.get(if protocol == Protocol::Grpc { "grpc-encoding" } else { "content-encoding" }).map(HeaderValue::as_bytes) {
            None | Some(b"identity") => Ok(None),
            Some(b"gzip") => Ok(Some(CompressionEncoding::Gzip)),
            Some(_) => Err(Refusal::Format),
        }?;
        let slot = timeout(limits.remaining(started), Arc::clone(&self.exports).acquire_owned()).await.ok().and_then(Result::ok).ok_or(Refusal::Capacity)?;
        self.waiting.get_or_create(&label).observe(started.elapsed().as_secs_f64());
        let (payload, packed) = timeout(limits.remaining(started), payload(protocol, coding, limits.body_bytes, body)).await??;
        let receiver = Arc::clone(self);
        let stored = spawn_blocking(move || {
            let _slot = slot;
            let payload = if packed { unpacked(limits.body_bytes, &payload)? } else { payload };
            let batch = Batch::decode(signal, protocol, &payload).map_err(Refusal::malformed)?;
            let record = async {
                match protocol {
                    Protocol::HttpJson => receiver.store.record(&batch, Timestamp::now(), None, &[]).await,
                    Protocol::Grpc | Protocol::HttpProtobuf => receiver.store.record_encoded(&batch, payload, Timestamp::now(), None, &[]).await,
                }
            };
            Handle::current().block_on(async { timeout(limits.remaining(started), record).await })?.map_err(Refusal::unstored)?;
            receiver.accepted.get_or_create(&label).inc_by(batch.record_count() as u64);
            Ok(())
        });
        stored.await.map_err(Refusal::unstored)?
    }
}

async fn payload(protocol: Protocol, coding: Option<CompressionEncoding>, limit: NonZero<u32>, body: &mut Body) -> Result<(Bytes, bool), Refusal> {
    let bytes = limit.get() as usize;
    match protocol {
        Protocol::Grpc => {
            let mut messages = Streaming::new_request(EncodedMessage, mem::take(body), coding, Some(bytes));
            let refused = |status: Status| match status.code() {
                Code::OutOfRange | Code::ResourceExhausted => Refusal::Size { limit },
                _ => Refusal::malformed(status.message()),
            };
            match (messages.message().await.map_err(refused)?, messages.message().await.map_err(refused)?) {
                (Some(message), None) => Ok((message, false)),
                (None, _) | (Some(_), Some(_)) => Err(Refusal::malformed("Expected one message")),
            }
        }
        Protocol::HttpProtobuf | Protocol::HttpJson => {
            let collected = Limited::new(body, bytes).collect().await.map(Collected::to_bytes);
            collected.map(|payload| (payload, coding.is_some())).map_err(|error| if error.is::<LengthLimitError>() { Refusal::Size { limit } } else { Refusal::Interrupted })
        }
    }
}

fn unpacked(limit: NonZero<u32>, packed: &[u8]) -> Result<Bytes, Refusal> {
    let plain = read(MultiGzDecoder::new(packed).take(u64::from(limit.get()) + 1)).map_err(Refusal::malformed)?;
    (plain.len() <= limit.get() as usize).then(|| plain.into()).ok_or(Refusal::Size { limit })
}

fn answer(protocol: Protocol, outcome: Result<(), Refusal>) -> Response {
    let media = [(CONTENT_TYPE, protocol.content_type())];
    match outcome {
        Ok(()) => {
            let body = match protocol {
                Protocol::Grpc => Body::new(EncodeBody::new_server(ProstEncoder::<()>::default(), stream::iter([Ok::<_, Status>(())]), None, SingleMessageCompressionOverride::Disable, None)),
                Protocol::HttpProtobuf => Body::empty(),
                Protocol::HttpJson => "{}".into(),
            };
            (media, body).into_response()
        }
        Err(refusal) => {
            let ((code, status), message) = (refusal.codes(), refusal.to_string());
            let is_malformed = matches!(refusal, Refusal::Content(_));
            let described = || Status::with_error_details_vec(code, &message, is_malformed.then(|| BadRequest::with_violation("", &message).into()));
            let refused = match protocol {
                Protocol::Grpc => described().into_http(),
                Protocol::HttpProtobuf => (status, media, described().details().to_vec()).into_response(),
                Protocol::HttpJson => {
                    let violation = is_malformed.then(|| json!({ "@type": BadRequest::TYPE_URL, "fieldViolations": [{ "description": message }] }));
                    (status, axum::Json(json!({ "code": i32::from(code), "message": message, "details": violation.as_slice() }))).into_response()
                }
            };
            ([("accept-encoding", "gzip"), ("grpc-accept-encoding", "gzip")], refused).into_response()
        }
    }
}
