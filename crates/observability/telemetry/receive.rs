use core::fmt;
use core::num::NonZero;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::error::Report;
use std::io;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{self, DefaultBodyLimit, Path, Request, State};
use axum::http::header::{ACCEPT, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use jiff::Timestamp;
use negotiator::preferred_media_types;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::{LogsService, LogsServiceServer};
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::{MetricsService, MetricsServiceServer};
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{TraceService, TraceServiceServer};
use opentelemetry_proto::tonic::collector::trace::v1::{ExportTraceServiceRequest, ExportTraceServiceResponse};
use prometheus_client::encoding::{EncodeLabelSet, prometheus_text, text};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::{Registry, Unit};
use prost::Message;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout};
use tonic::Code;
use tonic::codec::CompressionEncoding;
use tonic::service::Routes;
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::signals::{Batch, Encoding, Signal};
use crate::storage::{Query, QueryKind, StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub body_bytes: NonZero<u32> = const { NonZero::new(4 * 1024 * 1024).unwrap() },
    pub requests: NonZero<u16> = const { NonZero::new(8).unwrap() },
    pub body_timeout: Duration = Duration::from_secs(10),
}

#[derive(Clone)]
pub struct OtlpReceiver(Arc<Shared>);

impl fmt::Debug for OtlpReceiver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("OtlpReceiver").finish_non_exhaustive() }
}

struct Shared {
    statistics: ReceiverStatistics,
    store: TelemetryStore,
    limits: Limits,
    exports: Semaphore,
    queries: Semaphore,
}

#[derive(Clone)]
struct BodyReceived(Arc<AtomicBool>);

struct ReceiverStatistics {
    registry: Registry,
    accepted: Family<SignalLabel, Counter>,
    refused: Family<SignalLabel, Counter>,
    duration: Family<SignalLabel, Histogram, fn() -> Histogram>,
    evicted: Counter,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct SignalLabel {
    signal: &'static str,
}

#[derive(Deserialize)]
struct Baseline {
    baseline: Option<String>,
}

struct Refusal(StatusCode, Code, String);

impl Refusal {
    fn response(self, content_type: Option<&str>) -> Response {
        let Self(status, code, message) = self;
        match content_type.and_then(Encoding::from_content_type) {
            None if content_type.is_some_and(|media| media.starts_with("application/grpc")) => tonic::Status::new(code, message).into_http(),
            Some(Encoding::Json) => (status, axum::Json(serde_json::json!({ "code": i32::from(code), "message": message }))).into_response(),
            Some(Encoding::Protobuf) | None => {
                let body = tonic_types::Status { code: code.into(), message, ..tonic_types::Status::default() };
                (status, [(CONTENT_TYPE, Encoding::Protobuf.content_type())], body.encode_to_vec()).into_response()
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpReceiver {
    #[must_use]
    pub fn new(store: TelemetryStore, limits: Limits) -> Self {
        let [exports, queries] = [(); 2].map(|()| Semaphore::new(NonZero::<usize>::from(limits.requests).get()));
        Self(Arc::new(Shared { statistics: ReceiverStatistics::new(), store, limits, exports, queries }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        axum::serve(listener, self.router()).with_graceful_shutdown(shutdown).await
    }

    pub fn router(self) -> Router {
        let Self(receiver) = self;
        let routes = Router::new();
        #[cfg(feature = "viewer")]
        let routes = routes.route("/", get(async || axum::response::Html(include_str!("viewer.html"))));
        routes.route("/metrics", get(exposition)).route("/query/{kind}", get(run_query)).with_state(Arc::clone(&receiver)).merge(export_routes(&receiver))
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
    let status = encode(&mut body, &receiver.statistics.registry).map_or(StatusCode::INTERNAL_SERVER_ERROR, |()| StatusCode::OK);
    (status, [(CONTENT_TYPE, content_type), (VARY, "Accept")], body).into_response()
}

async fn run_query(
    State(receiver): State<Arc<Shared>>,
    Path(kind): Path<QueryKind>,
    extract::Query(query): extract::Query<Query>,
    extract::Query(Baseline { baseline }): extract::Query<Baseline>,
) -> Result<Response, (StatusCode, String)> {
    let _slot = receiver.queries.try_acquire().map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Query capacity is busy".to_owned()))?;
    receiver.store.search(kind, &query, baseline, Timestamp::now()).await.map(|result| axum::Json(result).into_response()).map_err(|error| {
        let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
        (status, Report::new(&error).to_string())
    })
}

// --- [INGESTION]

macro_rules! exports {
    ($($signal:ident: $service:ident, $server:ident, $request:ident, $reply:ident);+ $(;)?) => {
        $(
            #[tonic::async_trait]
            impl $service for Shared {
                async fn export(&self, request: tonic::Request<$request>) -> Result<tonic::Response<$reply>, tonic::Status> {
                    let complete = request.extensions().get::<BodyReceived>().ok_or_else(|| tonic::Status::internal("Missing body reception state"))?;
                    complete.0.store(true, Ordering::Relaxed);
                    self.ingest(Batch::$signal(request.into_inner())).await.map_err(|Refusal(_, code, message)| tonic::Status::new(code, message))?;
                    Ok(tonic::Response::new($reply::default()))
                }
            }
        )+

        fn export_routes(receiver: &Arc<Shared>) -> Router {
            let max_bytes = receiver.limits.body_bytes.get() as usize;
            let router = Router::new();
            $(
                let service = $server::from_arc(Arc::clone(receiver)).max_decoding_message_size(max_bytes)
                    .accept_compressed(CompressionEncoding::Gzip)
                    .send_compressed(CompressionEncoding::Gzip);
                let state = Arc::clone(receiver);
                let handler = post(move |complete, headers, body| receive(state, Signal::$signal, complete, headers, body))
                    .layer((RequestBodyLimitLayer::new(max_bytes), RequestDecompressionLayer::new(), DefaultBodyLimit::max(max_bytes)));
                let routes = Routes::from(Router::new().route(&format!("/v1/{}", Signal::$signal), handler)).add_service(service).into_axum_router();
                let router = router.merge(routes.route_layer(from_fn_with_state((Arc::clone(receiver), Signal::$signal), accept_export)));
            )+
            router
        }
    };
}

exports!(
    Metrics: MetricsService, MetricsServiceServer, ExportMetricsServiceRequest, ExportMetricsServiceResponse;
    Logs: LogsService, LogsServiceServer, ExportLogsServiceRequest, ExportLogsServiceResponse;
    Traces: TraceService, TraceServiceServer, ExportTraceServiceRequest, ExportTraceServiceResponse;
);

async fn accept_export(State((receiver, signal)): State<(Arc<Shared>, Signal)>, mut request: Request, next: Next) -> Response {
    let labels = SignalLabel { signal: signal.into() };
    let started = Instant::now();
    let response = match receiver.exports.try_acquire() {
        Ok(_slot) => {
            let media = content_type(request.headers()).map(str::to_owned);
            let complete = BodyReceived(Arc::new(AtomicBool::new(false)));
            request.extensions_mut().insert(complete.clone());
            let mut response = pin!(next.run(request));
            match timeout(receiver.limits.body_timeout, &mut response).await {
                Ok(answer) if answer.status() == StatusCode::PAYLOAD_TOO_LARGE && !complete.0.load(Ordering::Relaxed) =>
                    Refusal(StatusCode::PAYLOAD_TOO_LARGE, Code::ResourceExhausted, format!("OTLP request exceeds {} bytes", receiver.limits.body_bytes)).response(media.as_deref()),
                Ok(response) => response,
                Err(_) if complete.0.load(Ordering::Relaxed) => response.await,
                Err(_) => Refusal(StatusCode::REQUEST_TIMEOUT, Code::DeadlineExceeded, "Timed out receiving OTLP telemetry".to_owned()).response(media.as_deref()),
            }
        }
        Err(_) => Refusal(StatusCode::SERVICE_UNAVAILABLE, Code::Unavailable, "Telemetry receiver is busy".to_owned()).response(content_type(request.headers())),
    };
    let is_accepted = response.status().is_success() && tonic::Status::from_header_map(response.headers()).is_none_or(|status| status.code() == Code::Ok);
    if is_accepted {
        receiver.statistics.duration.get_or_create(&labels).observe(started.elapsed().as_secs_f64());
    } else {
        receiver.statistics.refused.get_or_create(&labels).inc();
    }
    response
}

async fn receive(receiver: Arc<Shared>, signal: Signal, Extension(complete): Extension<BodyReceived>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Response {
    complete.0.store(true, Ordering::Relaxed);
    let media = content_type(&headers);
    let stored = async {
        let encoding = media.and_then(Encoding::from_content_type);
        let encoding = encoding.ok_or_else(|| Refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, Code::Unimplemented, "Expected application/x-protobuf or application/json".to_owned()))?;
        let payload = body.map_err(|error| match error.status() {
            StatusCode::PAYLOAD_TOO_LARGE => Refusal(StatusCode::PAYLOAD_TOO_LARGE, Code::ResourceExhausted, error.body_text()),
            _ => Refusal(StatusCode::BAD_REQUEST, Code::InvalidArgument, error.body_text()),
        })?;
        let batch = Batch::decode(signal, encoding, &payload).map_err(|error| Refusal(StatusCode::BAD_REQUEST, Code::InvalidArgument, error.to_string()))?;
        receiver.ingest(batch).await.map(|()| encoding)
    };
    match stored.await {
        Ok(encoding) => {
            let answer = match encoding {
                Encoding::Protobuf => "",
                Encoding::Json => "{}",
            };
            ([(CONTENT_TYPE, encoding.content_type())], answer).into_response()
        }
        Err(refusal) => refusal.response(media),
    }
}

fn content_type(headers: &HeaderMap) -> Option<&str> { headers.get(CONTENT_TYPE)?.to_str().ok() }

impl Shared {
    async fn ingest(&self, batch: Batch) -> Result<(), Refusal> {
        let retained = self.store.record(&batch, Timestamp::now(), None).await.map_err(|error| match error {
            StoreError::TooLarge { .. } => Refusal(StatusCode::PAYLOAD_TOO_LARGE, Code::ResourceExhausted, error.to_string()),
            error => {
                tracing::error!(error = %Report::new(error), "Could not store OTLP telemetry");
                Refusal(StatusCode::SERVICE_UNAVAILABLE, Code::Unavailable, "Could not store OTLP telemetry".to_owned())
            }
        })?;
        self.statistics.accepted.get_or_create(&SignalLabel { signal: batch.signal().into() }).inc_by(batch.record_count() as u64);
        self.statistics.evicted.inc_by(retained.evicted);
        Ok(())
    }
}

impl ReceiverStatistics {
    fn new() -> Self {
        let statistics = Self {
            registry: Registry::default(),
            accepted: Family::default(),
            refused: Family::default(),
            duration: Family::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16))),
            evicted: Counter::default(),
        };
        let mut registry = Registry::with_prefix("otlp_receiver");
        registry.register("accepted_records", "Metric points, log records or spans accepted into storage", statistics.accepted.clone());
        registry.register("refused_batches", "Batches rejected before storage", statistics.refused.clone());
        registry.register("evicted_batches", "Batches removed from storage by the retention policy", statistics.evicted.clone());
        registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, statistics.duration.clone());
        Self { registry, ..statistics }
    }
}
