use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use core::{fmt, future, mem};
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, Read};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{self, Path, Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::Listener;
use flate2::bufread::MultiGzDecoder;
use futures::future::{Either, join_all, select};
use futures::{StreamExt, TryStreamExt, stream};
use http_body_util::{BodyExt, Collected, LengthLimitError, Limited};
use jiff::Timestamp;
use prometheus_client::encoding::prometheus_text;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::{Registry, Unit};
use prost::bytes::Bytes;
use reqwest::Url;
use serde_json::json;
use strum::VariantArray;
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, timeout};
use tonic::codec::{CompressionEncoding, EncodeBody, SingleMessageCompressionOverride, Streaming};
use tonic::service::Routes;
use tonic::transport::Server;
use tonic::{Code, Status};
use tonic_types::{BadRequest, StatusExt};

use self::partial::{Partial, received, reply};
use crate::export::{OtlpExporter, is_loopback};
use crate::http::EncodedMessage;
use crate::protocol::Protocol;
use crate::signals::{Signal, read};
use crate::storage::{Query, QueryKind, QueryResult, StoreError, TelemetryStore};

// --- [MODULES] -------------------------------------------------------------------------

mod partial;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub body_bytes: NonZero<u32> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub requests: NonZero<u16> = const { NonZero::new(8).unwrap() },
    pub timeout: Duration = Duration::from_secs(10),
    pub delivery_interval: Duration = Duration::from_secs(5),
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
    destinations: BTreeMap<String, OtlpExporter>,
    exports: Arc<Semaphore>,
    queries: Semaphore,
    registry: Registry,
    accepted: Family<[(&'static str, &'static str); 1], Counter>,
    rejected: Family<[(&'static str, &'static str); 1], Counter>,
    refused: Family<[(&'static str, &'static str); 2], Counter>,
    waiting: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
    duration: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
}

#[derive(Debug)]
struct Refusal {
    reason: &'static str,
    status: Status,
}

impl Refusal {
    fn new(reason: &'static str, code: Code, message: impl Into<String>) -> Self { Self { reason, status: Status::with_error_details_vec(code, message, None) } }

    fn oversized(limit: NonZero<u32>) -> Self { Self::new("size", Code::ResourceExhausted, format!("Expected at most {limit} bytes, packed and unpacked")) }

    fn malformed(error: impl fmt::Display) -> Self {
        let problem = excerpt(error);
        let details = BadRequest::with_violation("", &problem);
        Self { reason: "content", status: Status::with_error_details_vec(Code::InvalidArgument, problem, [details.into()]) }
    }

    fn unstored(error: impl Error) -> Self {
        tracing::error!(error = %Report::new(error), "Could not store OTLP telemetry");
        Self::new("storage", Code::Unavailable, "Could not store OTLP telemetry")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpReceiver {
    #[must_use]
    pub fn new(store: TelemetryStore, limits: Limits, destinations: impl IntoIterator<Item = (String, OtlpExporter)>) -> Self {
        let [exports, queries] = [(); 2].map(|()| Semaphore::new(NonZero::<usize>::from(limits.requests).get()));
        let (accepted, rejected, refused) = <(Family<_, _>, Family<_, _>, Family<_, _>)>::default();
        let [waiting, duration] = [(); 2].map(|()| Family::<_, _, fn() -> _>::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16))));
        let mut registry = Registry::with_prefix("otlp_receiver");
        registry.register("accepted_records", "Metric points, log records or spans accepted into storage", accepted.clone());
        registry.register("rejected_records", "Metric points, log records or spans that could not be read in an accepted batch", rejected.clone());
        registry.register("refused_batches", "Batches refused before storage, by reason", refused.clone());
        registry.register_with_unit("wait", "Time a batch waited for its turn", Unit::Seconds, waiting.clone());
        registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, duration.clone());
        Self(Arc::new(Shared { store, limits, destinations: destinations.into_iter().collect(), exports: Arc::new(exports), queries, registry, accepted, rejected, refused, waiting, duration }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        let (receiver, own) = (self.clone(), listener.local_addr()?);
        let is_near = own.ip().is_loopback() || own.ip().is_unspecified();
        let is_named = |endpoint: &Url| endpoint.host_str().is_some_and(|host| host.trim_matches(['[', ']']) == own.ip().to_string());
        let is_own = |endpoint: &Url| endpoint.port_or_known_default() == Some(own.port()) && (is_near && is_loopback(endpoint) || is_named(endpoint));
        let looped = receiver.0.destinations.iter().find(|(_, exporter)| exporter.endpoints().any(is_own));
        looped.map_or(Ok(()), |(destination, _)| Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the endpoint of {destination} is this receiver itself, at {own}"))))?;
        let (requests, within) = (NonZero::<u32>::from(receiver.0.limits.requests).get(), receiver.0.limits.timeout);
        let connections = stream::unfold(listener, async |mut open: TcpListener| {
            let (connection, _) = Listener::accept(&mut open).await;
            Some((Ok::<_, !>(connection), open))
        });
        let server = Server::builder().accept_http1(true).max_concurrent_streams(requests).initial_connection_window_size(i32::MAX.cast_unsigned()).http2_keepalive_interval(Some(within));
        let serving = server.serve_with_incoming_shutdown(Routes::from(self.router()), connections, shutdown);
        let Either::Left((ended, _)) = select(pin!(serving), pin!(receiver.forward())).await;
        ended.map_err(io::Error::other)?;
        receiver.0.exports.acquire_many(requests).await.map(drop).map_err(io::Error::other)
    }

    pub async fn forward(&self) -> ! {
        join_all(self.0.destinations.iter().map(|(destination, exporter)| self.0.forward(destination, exporter))).await;
        future::pending().await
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

// --- [FORWARDING]

impl Shared {
    async fn forward(&self, destination: &str, exporter: &OtlpExporter) -> ! {
        loop {
            match self.store.deliver(exporter, destination, Timestamp::now()).await {
                Ok(export) => {
                    export.warnings.iter().for_each(|warning| tracing::warn!(destination, %warning, "Destination accepted OTLP telemetry with a warning"));
                    export.refused.iter().for_each(|lost| tracing::error!(destination, signal = %lost.signal, records = lost.records, reason = %lost.reason, "Destination refused OTLP telemetry"));
                    export.failures.iter().for_each(|failure| tracing::warn!(destination, signal = %failure.signal, error = %Report::new(&failure.error), "OTLP telemetry waits for its destination"));
                }
                Err(error) => tracing::error!(destination, error = %Report::new(error), "Could not read the OTLP telemetry owed to a destination"),
            }
            sleep(self.limits.delivery_interval).await;
        }
    }
}

// --- [QUERIES]

async fn exposition(State(receiver): State<Arc<Shared>>) -> Result<impl IntoResponse, StatusCode> {
    let mut body = String::new();
    prometheus_text::encode(&mut body, &receiver.registry).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(([(CONTENT_TYPE, prometheus_text::CONTENT_TYPE)], body))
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
    let media = head.headers.get(CONTENT_TYPE).and_then(|media| Protocol::from_content_type(media.to_str().ok()?));
    let protocol = media.filter(|stated| (*stated == Protocol::Grpc) == is_grpc);
    let coding = match head.headers.get(if is_grpc { "grpc-encoding" } else { "content-encoding" }).map(HeaderValue::as_bytes) {
        None | Some(b"identity") => Some(None),
        Some(b"gzip") => Some(Some(CompressionEncoding::Gzip)),
        Some(_) => None,
    };
    let outcome = match protocol.zip(coding) {
        Some((protocol, coding)) => receiver.ingest(started, signal, protocol, coding, &mut body).await,
        None => Err(Refusal::new("format", Code::Unimplemented, "Expected OTLP in protobuf or JSON, plain or packed with gzip")),
    };
    let label = ("signal", signal.into());
    match &outcome {
        Ok(_) => receiver.duration.get_or_create(&[label]).observe(started.elapsed().as_secs_f64()),
        Err(Refusal { reason, .. }) => {
            receiver.refused.get_or_create(&[label, ("reason", *reason)]).inc();
            let unread = body.into_data_stream().try_for_each(|_| future::ready(Ok(())));
            drop(timeout(receiver.limits.remaining(started), unread).await);
        }
    }
    answer(protocol.unwrap_or_default(), outcome)
}

impl Shared {
    async fn ingest(self: &Arc<Self>, started: Instant, signal: Signal, protocol: Protocol, coding: Option<CompressionEncoding>, body: &mut Body) -> Result<Option<Partial>, Refusal> {
        let (receiver, limits, label) = (Arc::clone(self), self.limits, [("signal", signal.into())]);
        let late = |_| Refusal::new("time", Code::Unavailable, "Timed out receiving and storing OTLP telemetry");
        let turn = timeout(limits.remaining(started), Arc::clone(&self.exports).acquire_owned()).await;
        let slot = turn.ok().and_then(Result::ok).ok_or_else(|| Refusal::new("capacity", Code::Unavailable, "Telemetry receiver is busy"))?;
        self.waiting.get_or_create(&label).observe(started.elapsed().as_secs_f64());
        let payload = timeout(limits.remaining(started), payload(protocol, coding, limits.body_bytes, body)).await.map_err(late)??;
        let stored = spawn_blocking(move || {
            let _slot = slot;
            let plain = if protocol == Protocol::Grpc || coding.is_none() { payload } else { unpacked(limits.body_bytes, &payload)? };
            let (batch, message, partial) = received(signal, protocol, plain).map_err(Refusal::malformed)?;
            let owed = receiver.destinations.keys().map(String::as_str).collect::<Vec<_>>();
            let record = async { timeout(limits.remaining(started), receiver.store.record_encoded(&batch, message, Timestamp::now(), None, &owed)).await };
            Handle::current().block_on(record).map_err(late)?.map_err(Refusal::unstored)?;
            receiver.accepted.get_or_create(&label).inc_by(batch.record_count() as u64);
            receiver.rejected.get_or_create(&label).inc_by(partial.as_ref().map_or(0, |held| held.rejected));
            Ok(partial)
        });
        stored.await.map_err(Refusal::unstored)?
    }
}

async fn payload(protocol: Protocol, coding: Option<CompressionEncoding>, limit: NonZero<u32>, body: &mut Body) -> Result<Bytes, Refusal> {
    let bytes = limit.get() as usize;
    match protocol {
        Protocol::Grpc => {
            let messages = Streaming::new_request(EncodedMessage, mem::take(body), coding, Some(bytes)).take(2).try_collect::<Vec<_>>().await;
            let messages = messages.map_err(|status: Status| match status.code() {
                Code::OutOfRange | Code::ResourceExhausted => Refusal::oversized(limit),
                _ => Refusal::malformed(status.message()),
            })?;
            <[Bytes; 1]>::try_from(messages).map(|[message]| message).map_err(|_| Refusal::malformed("Expected one message"))
        }
        Protocol::HttpProtobuf | Protocol::HttpJson => {
            let collected = Limited::new(body, bytes).collect().await.map(Collected::to_bytes);
            collected.map_err(|error| match error.downcast_ref::<LengthLimitError>() {
                Some(_) => Refusal::oversized(limit),
                None => Refusal::new("interrupted", Code::Unavailable, "Request ended before its body"),
            })
        }
    }
}

fn unpacked(limit: NonZero<u32>, packed: &[u8]) -> Result<Bytes, Refusal> {
    let plain = read(MultiGzDecoder::new(packed).take(u64::from(limit.get()) + 1)).map_err(Refusal::malformed)?;
    (plain.len() <= limit.get() as usize).then(|| plain.into()).ok_or_else(|| Refusal::oversized(limit))
}

fn answer(protocol: Protocol, outcome: Result<Option<Partial>, Refusal>) -> Response {
    let media = [(CONTENT_TYPE, protocol.content_type())];
    match (outcome, protocol) {
        (Ok(partial), Protocol::Grpc) => {
            let message = stream::iter([Ok::<_, Status>(reply(protocol, partial))]);
            (media, Body::new(EncodeBody::new_server(EncodedMessage, message, None, SingleMessageCompressionOverride::Disable, None))).into_response()
        }
        (Ok(partial), Protocol::HttpProtobuf | Protocol::HttpJson) => (media, reply(protocol, partial)).into_response(),
        (Err(Refusal { status, .. }), _) => {
            let code = match status.code() {
                Code::Unimplemented => StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Code::InvalidArgument => StatusCode::BAD_REQUEST,
                Code::ResourceExhausted => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            let refused = match protocol {
                Protocol::Grpc => status.into_http(),
                Protocol::HttpProtobuf => (code, media, status.details().to_vec()).into_response(),
                Protocol::HttpJson => {
                    let (message, details) = (status.message(), status.get_details_bad_request());
                    let violation = details.map(|_| json!({ "@type": BadRequest::TYPE_URL, "fieldViolations": [{ "description": message }] }));
                    (code, axum::Json(json!({ "code": i32::from(status.code()), "message": message, "details": violation.as_slice() }))).into_response()
                }
            };
            ([("accept-encoding", "gzip"), ("grpc-accept-encoding", "gzip")], refused).into_response()
        }
    }
}

fn excerpt(text: impl fmt::Display) -> String {
    let mut kept = text.to_string();
    kept.truncate(kept.floor_char_boundary(4096));
    kept
}
