use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::io;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{self, DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::header::{ACCEPT, CONTENT_ENCODING, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::FutureExt;
use futures::future::BoxFuture;
use jiff::Timestamp;
use negotiator::preferred_media_types;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prometheus_client::encoding::{EncodeLabelSet, prometheus_text, text};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::{Registry, Unit};
use prost::Message;
use strum::VariantArray;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout};
use tonic::codec::CompressionEncoding;
use tonic::server::UnaryService;
use tonic::{Code, Status};
use tonic_prost::ProstCodec;
use tower_http::decompression::RequestDecompressionLayer;

use crate::signals::{Batch, Protocol, Signal};
use crate::storage::{Query, QueryKind, StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub body_bytes: NonZero<u32> = const { NonZero::new(4 * 1024 * 1024).unwrap() },
    pub requests: NonZero<u16> = const { NonZero::new(8).unwrap() },
    pub timeout: Duration = Duration::from_secs(10),
}

#[derive(Clone)]
pub struct OtlpReceiver(Arc<Shared>);

impl fmt::Debug for OtlpReceiver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("OtlpReceiver").finish_non_exhaustive() }
}

struct Shared {
    store: TelemetryStore,
    limits: Limits,
    exports: Semaphore,
    queries: Semaphore,
    registry: Registry,
    accepted: Family<SignalLabel, Counter>,
    refused: Family<SignalLabel, Counter>,
    duration: Family<SignalLabel, Histogram, fn() -> Histogram>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct SignalLabel {
    signal: &'static str,
}

struct Ingestion(Arc<Shared>);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpReceiver {
    #[must_use]
    pub fn new(store: TelemetryStore, limits: Limits) -> Self {
        let [exports, queries] = [(); 2].map(|()| Semaphore::new(NonZero::<usize>::from(limits.requests).get()));
        let (accepted, refused) = <(Family<_, _>, Family<_, _>)>::default();
        let duration = Family::<_, _, fn() -> _>::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16)));
        let mut registry = Registry::with_prefix("otlp_receiver");
        registry.register("accepted_records", "Metric points, log records or spans accepted into storage", accepted.clone());
        registry.register("refused_batches", "Batches rejected before storage", refused.clone());
        registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, duration.clone());
        Self(Arc::new(Shared { store, limits, exports, queries, registry, accepted, refused, duration }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        axum::serve(listener, self.router()).with_graceful_shutdown(shutdown).await
    }

    pub fn router(self) -> Router {
        let max_bytes = self.0.limits.body_bytes.get() as usize;
        let bounded = (RequestDecompressionLayer::new().pass_through_unaccepted(true), DefaultBodyLimit::max(max_bytes));
        let routes = Signal::VARIANTS.iter().fold(Router::new(), |routes, &signal| {
            let handler = move |receiver, request| receive(receiver, signal, request);
            routes.route(&format!("/v1/{signal}"), post(handler).layer(bounded.clone())).route(signal.grpc_path(), post(handler))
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

async fn run_query(State(receiver): State<Arc<Shared>>, Path(kind): Path<QueryKind>, extract::Query(query): extract::Query<Query>) -> Result<Response, (StatusCode, String)> {
    let _slot = receiver.queries.try_acquire().map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Query capacity is busy".to_owned()))?;
    receiver.store.search(kind, &query, Timestamp::now()).await.map(|result| axum::Json(result).into_response()).map_err(|error| {
        let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
        (status, Report::new(&error).to_string())
    })
}

// --- [INGESTION]

async fn receive(State(receiver): State<Arc<Shared>>, signal: Signal, request: Request) -> Response {
    let (labels, started) = (SignalLabel { signal: signal.into() }, Instant::now());
    let is_grpc = request.uri().path() == signal.grpc_path();
    let protocol =
        if is_grpc { Some(Protocol::Grpc) } else { request.headers().get(CONTENT_TYPE).and_then(|media| Protocol::from_content_type(media.to_str().ok()?)).filter(|stated| *stated != Protocol::Grpc) };
    let response = match receiver.exports.try_acquire() {
        Ok(_slot) => {
            let work = async {
                match signal {
                    _ if !is_grpc => answer(protocol, receiver.post(signal, protocol, request).await),
                    Signal::Metrics => unary::<ExportMetricsServiceRequest>(&receiver, request).await,
                    Signal::Logs => unary::<ExportLogsServiceRequest>(&receiver, request).await,
                    Signal::Traces => unary::<ExportTraceServiceRequest>(&receiver, request).await,
                }
            };
            timeout(receiver.limits.timeout, work).await.unwrap_or_else(|_| answer(protocol, Err(Status::unavailable("Timed out receiving OTLP telemetry"))))
        }
        Err(_) => answer(protocol, Err(Status::unavailable("Telemetry receiver is busy"))),
    };
    if response.status().is_success() && Status::from_header_map(response.headers()).is_none_or(|status| status.code() == Code::Ok) {
        receiver.duration.get_or_create(&labels).observe(started.elapsed().as_secs_f64());
    } else {
        receiver.refused.get_or_create(&labels).inc();
    }
    response
}

async fn unary<Export>(receiver: &Arc<Shared>, request: Request) -> Response
where
    Export: Message + Default + 'static,
    Batch: From<Export>,
{
    let grpc = tonic::server::Grpc::new(ProstCodec::<(), Export>::default()).max_decoding_message_size(receiver.limits.body_bytes.get() as usize);
    grpc.accept_compressed(CompressionEncoding::Gzip).send_compressed(CompressionEncoding::Gzip).unary(Ingestion(Arc::clone(receiver)), request).await.map(Body::new)
}

impl<Export: Send + 'static> UnaryService<Export> for Ingestion
where Batch: From<Export>
{
    type Response = ();
    type Future = BoxFuture<'static, Result<tonic::Response<()>, Status>>;

    fn call(&mut self, request: tonic::Request<Export>) -> Self::Future {
        let Self(receiver) = self;
        let receiver = Arc::clone(receiver);
        async move { receiver.ingest(request.into_inner().into()).await.map(tonic::Response::new) }.boxed()
    }
}

fn answer(protocol: Option<Protocol>, outcome: Result<(), Status>) -> Response {
    let protocol = protocol.unwrap_or_default();
    let media = [(CONTENT_TYPE, protocol.content_type())];
    let status = |refusal: &Status| match refusal.code() {
        Code::InvalidArgument => StatusCode::BAD_REQUEST,
        Code::ResourceExhausted => StatusCode::PAYLOAD_TOO_LARGE,
        Code::Unimplemented => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    match (protocol, outcome) {
        (Protocol::HttpJson, Ok(())) => (media, "{}").into_response(),
        (Protocol::Grpc | Protocol::HttpProtobuf, Ok(())) => (media, "").into_response(),
        (Protocol::Grpc, Err(refusal)) => refusal.into_http(),
        (Protocol::HttpJson, Err(refusal)) => (status(&refusal), axum::Json(serde_json::json!({ "code": i32::from(refusal.code()), "message": refusal.message() }))).into_response(),
        (Protocol::HttpProtobuf, Err(refusal)) => {
            let body = tonic_types::Status { code: refusal.code().into(), message: refusal.message().to_owned(), ..tonic_types::Status::default() };
            (status(&refusal), media, body.encode_to_vec()).into_response()
        }
    }
}

impl Shared {
    async fn post(&self, signal: Signal, protocol: Option<Protocol>, request: Request) -> Result<(), Status> {
        let protocol = protocol.ok_or_else(|| Status::unimplemented("Expected application/x-protobuf or application/json"))?;
        request.headers().get(CONTENT_ENCODING).is_none_or(|coding| coding == "identity").ok_or_else(|| Status::unimplemented("Expected gzip or identity encoding"))?;
        let payload = Bytes::from_request(request, &()).await.map_err(|error| match error.status() {
            StatusCode::PAYLOAD_TOO_LARGE => Status::resource_exhausted(error.body_text()),
            _ => Status::invalid_argument(error.body_text()),
        })?;
        self.ingest(Batch::decode(signal, protocol.encoding(), &payload).map_err(|error| Status::invalid_argument(error.to_string()))?).await
    }

    async fn ingest(&self, batch: Batch) -> Result<(), Status> {
        self.store.record(&batch, Timestamp::now(), None, &[]).await.map_err(|error| {
            tracing::error!(error = %Report::new(error), "Could not store OTLP telemetry");
            Status::unavailable("Could not store OTLP telemetry")
        })?;
        self.accepted.get_or_create(&SignalLabel { signal: batch.signal().into() }).inc_by(batch.record_count() as u64);
        Ok(())
    }
}
