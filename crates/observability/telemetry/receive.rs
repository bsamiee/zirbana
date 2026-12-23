use core::fmt;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::error::Report;
use std::io::{self, Read};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{self, DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::header::{ACCEPT, CONTENT_ENCODING, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use flate2::read::MultiGzDecoder;
use jiff::Timestamp;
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
use tokio::time::Instant;
use tonic::Code;
use tonic::codec::CompressionEncoding;
use tonic::service::Routes;
use tonic_types::Status;

use crate::signals::{Batch, Encoding, Signal};
use crate::storage::{Query, QueryKind, StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub body_bytes: NonZero<u32>,
    pub requests: NonZero<u16>,
    pub body_timeout: Duration,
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
    slots: Arc<Semaphore>,
    queries: Semaphore,
}

#[derive(Clone)]
struct RequestTiming {
    at: Timestamp,
    started: Instant,
    received: Arc<AtomicBool>,
}

#[derive(Deserialize)]
struct Compare {
    baseline: String,
}

struct ReceiverStatistics {
    registry: Registry,
    accepted: Family<SignalLabel, Counter>,
    refused: Family<SignalLabel, Counter>,
    duration: Family<SignalLabel, Histogram>,
    evicted: Counter,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct SignalLabel {
    signal: &'static str,
}

impl From<Signal> for SignalLabel {
    fn from(signal: Signal) -> Self { Self { signal: signal.into() } }
}

struct ReceiveError(StatusCode, Code, String);

impl ReceiveError {
    const fn invalid(message: String) -> Self { Self(StatusCode::BAD_REQUEST, Code::InvalidArgument, message) }

    fn media(message: &str) -> Self { Self(StatusCode::UNSUPPORTED_MEDIA_TYPE, Code::Unimplemented, message.to_owned()) }

    fn size(message: impl Into<String>) -> Self { Self(StatusCode::PAYLOAD_TOO_LARGE, Code::ResourceExhausted, message.into()) }

    fn retry(message: &str) -> Self { Self(StatusCode::SERVICE_UNAVAILABLE, Code::Unavailable, message.to_owned()) }

    fn response(self, format: Encoding) -> Response {
        let Self(status, code, message) = self;
        let code = i32::from(code);
        match format {
            Encoding::Protobuf => (status, [(CONTENT_TYPE, format.content_type())], Status { code, message, ..Status::default() }.encode_to_vec()).into_response(),
            Encoding::Json => (status, axum::Json(serde_json::json!({"code":code, "message":message}))).into_response(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpReceiver {
    #[must_use]
    pub fn new(store: TelemetryStore, limits: Limits) -> Self {
        let requests = NonZero::<usize>::from(limits.requests).get();
        Self(Arc::new(Shared { statistics: ReceiverStatistics::new(), store, limits, slots: Arc::new(Semaphore::new(requests)), queries: Semaphore::new(requests) }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        axum::serve(listener, self.router()).with_graceful_shutdown(shutdown).await
    }

    pub fn router(self) -> Router {
        let Self(receiver) = self;
        let routes = Router::new();
        #[cfg(feature = "viewer")]
        let routes = routes.route("/", get(async || axum::response::Html(include_str!("viewer.html"))));
        routes
            .route("/metrics", get(exposition))
            .route("/query/compare", get(compare_deployments))
            .route("/query/{kind}", get(run_query))
            .route("/v1/{signal}", post(receive))
            .layer(DefaultBodyLimit::max(receiver.limits.body_bytes.get() as usize))
            .with_state(Arc::clone(&receiver))
            .merge(grpc_routes(receiver))
    }
}

// --- [QUERIES]

async fn exposition(State(receiver): State<Arc<Shared>>, headers: HeaderMap) -> Response { receiver.statistics.exposition(&headers) }

async fn run_query(State(receiver): State<Arc<Shared>>, Path(kind): Path<QueryKind>, extract::Query(query): extract::Query<Query>) -> Result<Response, (StatusCode, String)> {
    let _slot = receiver.queries.try_acquire().map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Query capacity is busy".to_owned()))?;
    let now = Timestamp::now();
    match kind {
        QueryKind::All | QueryKind::Logs | QueryKind::Metrics | QueryKind::Traces => receiver.store.batches(&query, kind.signals(), now).await.map(|page| axum::Json(page).into_response()),
        QueryKind::Errors => receiver.store.errors(&query, now).await.map(|page| axum::Json(page).into_response()),
        QueryKind::Services => receiver.store.latencies(&query, now).await.map(|page| axum::Json(page).into_response()),
    }
    .map_err(|error| query_error(&error))
}

async fn compare_deployments(
    State(receiver): State<Arc<Shared>>,
    extract::Query(query): extract::Query<Query>,
    extract::Query(Compare { baseline: baseline_id }): extract::Query<Compare>,
) -> Result<Response, (StatusCode, String)> {
    let _slot = receiver.queries.try_acquire().map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Query capacity is busy".to_owned()))?;
    query.deployment.as_ref().filter(|id| !id.is_empty() && !baseline_id.is_empty()).ok_or_else(|| (StatusCode::BAD_REQUEST, "Provide both deployment IDs".to_owned()))?;
    let other = Query { deployment: Some(baseline_id), ..query.clone() };
    let now = Timestamp::now();
    let (current, baseline) = futures::future::join(receiver.store.latencies(&query, now), receiver.store.latencies(&other, now)).await;
    match (current, baseline) {
        (Ok(current), Ok(baseline)) => Ok(axum::Json(current.compare(baseline)).into_response()),
        (Err(error), _) | (_, Err(error)) => Err(query_error(&error)),
    }
}

fn query_error(error: &StoreError) -> (StatusCode, String) {
    let status = match error {
        StoreError::Times { .. } | StoreError::Trace(_) | StoreError::Cursor(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Report::new(error).to_string())
}

// --- [INGESTION]

async fn receive(State(receiver): State<Arc<Shared>>, Path(signal): Path<Signal>, request: Request) -> Response {
    let encoding = request.headers().get(CONTENT_TYPE).and_then(|header| header.to_str().ok()).and_then(Encoding::from_content_type);
    let stored = match encoding {
        Some(format) => store(&receiver, signal, request, format).await,
        None => Err(ReceiveError::media("Expected application/x-protobuf or application/json")),
    };
    let format = encoding.unwrap_or(Encoding::Protobuf);
    match stored {
        Ok(()) => {
            let body = match format {
                Encoding::Protobuf => "",
                Encoding::Json => "{}",
            };
            ([(CONTENT_TYPE, format.content_type())], body).into_response()
        }
        Err(error) => {
            receiver.statistics.refuse(signal);
            error.response(format)
        }
    }
}

async fn store(receiver: &Shared, signal: Signal, request: Request, format: Encoding) -> Result<(), ReceiveError> {
    let arrived = Timestamp::now();
    let start = Instant::now();
    let slot = Arc::clone(&receiver.slots).try_acquire_owned().map_err(|_| ReceiveError::retry("Telemetry receiver is busy"))?;
    let mut encodings = request.headers().get_all(CONTENT_ENCODING).iter();
    let compressed = match (encodings.next(), encodings.next()) {
        (None, _) => false,
        (Some(header), None) => match header.to_str().ok().map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("gzip") => true,
            Some(value) if value.eq_ignore_ascii_case("identity") => false,
            _ => return Err(ReceiveError::media("Expected gzip or identity content encoding")),
        },
        (Some(_), Some(_)) => return Err(ReceiveError::media("Expected gzip or identity content encoding")),
    };
    let encoded = tokio::time::timeout(receiver.limits.body_timeout, Bytes::from_request(request, receiver)).await.map_err(|_| ReceiveError::retry("Timed out reading the telemetry body"))?.map_err(
        |error| match error.status() {
            StatusCode::PAYLOAD_TOO_LARGE => ReceiveError::size(error.body_text()),
            _ => ReceiveError::invalid(error.body_text()),
        },
    )?;
    let limit = receiver.limits.body_bytes.get();
    let (batch, _slot) = tokio::task::spawn_blocking(move || {
        let payload = if compressed {
            let mut decoded = Vec::new();
            MultiGzDecoder::new(encoded.as_ref()).take(u64::from(limit) + 1).read_to_end(&mut decoded).map_err(|error| ReceiveError::invalid(error.to_string()))?;
            (decoded.len() <= limit as usize).ok_or_else(|| ReceiveError::size("Decoded telemetry exceeds the request limit"))?;
            Bytes::from(decoded)
        } else {
            encoded
        };
        let batch = Batch::decode(signal, format, &payload).map_err(|error| ReceiveError::invalid(error.to_string()))?;
        Ok::<_, ReceiveError>((batch, slot))
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, "Could not decode OTLP telemetry");
        ReceiveError::retry("Could not decode OTLP telemetry")
    })??;
    receiver.ingest(batch, arrived, start).await
}

impl Shared {
    async fn ingest(&self, batch: Batch, arrived: Timestamp, start: Instant) -> Result<(), ReceiveError> {
        let retained = self.store.record(&batch, arrived, None).await.map_err(|error| match error {
            StoreError::TooLarge { .. } => ReceiveError::size(error.to_string()),
            error => {
                tracing::error!(error = %Report::new(error), "Could not store OTLP telemetry");
                ReceiveError::retry("Could not store OTLP telemetry")
            }
        })?;
        self.statistics.accept(&batch, retained.evicted, start.elapsed());
        Ok(())
    }
}

// --- [GRPC]

async fn receive_grpc(receiver: Arc<Shared>, signal: Signal, mut request: Request, next: Next) -> Response {
    let response = match receiver.slots.try_acquire() {
        Ok(_slot) => {
            let complete = Arc::new(AtomicBool::new(false));
            request.extensions_mut().insert(RequestTiming { at: Timestamp::now(), started: Instant::now(), received: Arc::clone(&complete) });
            let mut call = core::pin::pin!(next.run(request));
            match tokio::time::timeout(receiver.limits.body_timeout, &mut call).await {
                Ok(response) => response,
                Err(_) if complete.load(Ordering::Acquire) => call.await,
                Err(_) => tonic::Status::unavailable("Timed out receiving telemetry").into_http(),
            }
        }
        Err(_) => tonic::Status::unavailable("Telemetry receiver is busy").into_http(),
    };
    let refused = response
        .extensions()
        .get::<tonic::Status>()
        .map_or_else(|| tonic::Status::from_header_map(response.headers()).is_some_and(|status| status.code() != Code::Ok), |status| status.code() != Code::Ok);
    if refused {
        receiver.statistics.refuse(signal);
    }
    response
}

macro_rules! grpc_signals {
    ($($signal:ident: $service:ident, $server:ident, $request:ident, $reply:ident);+ $(;)?) => {
        $(
            #[tonic::async_trait]
            impl $service for Shared {
                async fn export(&self, request: tonic::Request<$request>) -> Result<tonic::Response<$reply>, tonic::Status> {
                    let RequestTiming { at, started, received } = request.extensions().get::<RequestTiming>().ok_or_else(|| tonic::Status::internal("Missing request arrival"))?;
                    received.store(true, Ordering::Release);
                    let (at, started) = (*at, *started);
                    self.ingest(Batch::$signal(request.into_inner()), at, started).await.map_err(|ReceiveError(_, code, message)| tonic::Status::new(code, message))?;
                    Ok(tonic::Response::new($reply::default()))
                }
            }
        )+

        fn grpc_routes(receiver: Arc<Shared>) -> Router {
            let max_bytes = receiver.limits.body_bytes.get() as usize;
            let router = Router::new();
            $(
                let state = Arc::clone(&receiver);
                let service = $server::from_arc(Arc::clone(&receiver)).max_decoding_message_size(max_bytes)
                    .accept_compressed(CompressionEncoding::Gzip)
                    .send_compressed(CompressionEncoding::Gzip);
                let routes = Routes::from(Router::new()).add_service(service).into_axum_router()
                    .route_layer(from_fn(move |request, next| receive_grpc(Arc::clone(&state), Signal::$signal, request, next)));
                let router = router.merge(routes);
            )+
            router
        }
    };
}

grpc_signals!(
    Metrics: MetricsService, MetricsServiceServer, ExportMetricsServiceRequest, ExportMetricsServiceResponse;
    Logs: LogsService, LogsServiceServer, ExportLogsServiceRequest, ExportLogsServiceResponse;
    Traces: TraceService, TraceServiceServer, ExportTraceServiceRequest, ExportTraceServiceResponse;
);

// --- [STATISTICS]

impl ReceiverStatistics {
    fn new() -> Self {
        let mut registry = Registry::with_prefix("otlp_receiver");
        let accepted = Family::default();
        let refused = Family::default();
        let evicted = Counter::default();
        let buckets: fn() -> Histogram = || Histogram::new(exponential_buckets(0.001, 2.0, 16));
        let duration = Family::new_with_constructor(buckets);
        registry.register("accepted_records", "Metric points, log records or spans accepted into storage", accepted.clone());
        registry.register("refused_batches", "Batches rejected before storage", refused.clone());
        registry.register("evicted_batches", "Batches removed from storage by the retention policy", evicted.clone());
        registry.register_with_unit("ingest_duration", "Time to decode and retain an accepted batch", Unit::Seconds, duration.clone());
        Self { registry, accepted, refused, duration, evicted }
    }

    fn accept(&self, batch: &Batch, evicted: u64, elapsed: Duration) {
        let labels = SignalLabel::from(batch.signal());
        self.accepted.get_or_create(&labels).inc_by(batch.record_count() as u64);
        self.evicted.inc_by(evicted);
        self.duration.get_or_create(&labels).observe(elapsed.as_secs_f64());
    }

    fn refuse(&self, signal: Signal) { self.refused.get_or_create(&signal.into()).inc(); }

    fn exposition(&self, headers: &HeaderMap) -> Response {
        let openmetrics = "application/openmetrics-text; version=1.0.0; charset=utf-8";
        let accepted = headers.get_all(ACCEPT);
        let preference = |kind: &str, content_type: &str, version: &str| {
            accepted
                .iter()
                .filter_map(|header| header.to_str().ok())
                .flat_map(|header| header.split(','))
                .filter_map(|range| {
                    let mut values = range.split(';').map(str::trim);
                    let specificity = match values.next()? {
                        media if media.eq_ignore_ascii_case(content_type) => 2,
                        media if media.strip_suffix("/*").is_some_and(|prefix| prefix.eq_ignore_ascii_case(kind)) => 1,
                        "*/*" => 0,
                        _ => return None,
                    };
                    let (quality, version) = values.filter_map(|parameter| parameter.split_once('=')).try_fold((1.0_f32, false), |(quality, exact), (name, value)| match name.trim() {
                        name if name.eq_ignore_ascii_case("version") => (value.trim().trim_matches('"') == version).then_some((quality, true)),
                        name if name.eq_ignore_ascii_case("q") => value.trim().parse::<f32>().ok().filter(|value| (0.0..=1.0).contains(value)).map(|weight| (weight, exact)),
                        _ => Some((quality, exact)),
                    })?;
                    Some(((specificity, version), quality))
                })
                .max_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.total_cmp(&right.1)))
                .map_or(0.0, |(_, quality)| quality)
        };
        let encode = |content_type: &'static str, format: fn(&mut String, &Registry) -> fmt::Result| {
            let mut output = String::new();
            match format(&mut output, &self.registry) {
                Ok(()) => ([(CONTENT_TYPE, content_type)], output).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        };
        let open = preference("application", "application/openmetrics-text", "1.0.0");
        let plain = preference("text", "text/plain", "0.0.4");
        let response = match (open, plain) {
            (0.0, 0.0) if accepted.iter().next().is_some() => StatusCode::NOT_ACCEPTABLE.into_response(),
            (open, plain) if plain > open => encode(prometheus_text::CONTENT_TYPE, prometheus_text::encode),
            _ => encode(openmetrics, text::encode),
        };
        ([(VARY, "Accept")], response).into_response()
    }
}
