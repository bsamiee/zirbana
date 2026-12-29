use core::{error::Error, fmt, future, mem, num::NonZero, pin::pin, time::Duration};
use std::io::{self, Read};
use std::sync::Arc;
use std::{collections::BTreeMap, error::Report};

use axum::extract::{self, Path, Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::Listener;
use axum::{Router, body::Body};
use flate2::bufread::MultiGzDecoder;
use futures::future::{Either, join, join_all, select};
use futures::{FutureExt, TryStreamExt, stream};
use http_body_util::{BodyExt, Collected, LengthLimitError, Limited};
use jiff::Timestamp;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::{Registry, Unit};
use prometheus_client::{encoding::prometheus_text, metrics::counter::Counter, metrics::family::Family, metrics::gauge::Gauge};
use reqwest::Url;
use serde_json::json;
use strum::VariantArray;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::time::{Instant, timeout};
use tokio::{net::TcpListener, runtime::Handle, task::spawn_blocking};
use tonic::codec::{CompressionEncoding, EncodeBody, SingleMessageCompressionOverride};
use tonic::{Code, Status, service::Routes, transport::Server};
use tonic_types::{BadRequest, StatusExt};
use uuid::Uuid;

use self::messages::{decode_batch, encode_response};
use crate::Protocol;
use crate::export::{BATCH_ID, BATCH_TIME, HISTORY_TIME, OtlpExporter, is_loopback};
use crate::otlp::{GrpcBytesCodec, PartialSuccess, decode_grpc_message, read_json};
use crate::signals::{Signal, excerpt, read};
use crate::storage::{Query, QueryKind, QueryResult, Receipt, StoreError, TelemetryStore};

// --- [MODULES] -------------------------------------------------------------------------

mod messages;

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
pub struct OtlpReceiver(Arc<ReceiverState>);

#[derive(Debug)]
struct ReceiverState {
    store: TelemetryStore,
    limits: Limits,
    destinations: BTreeMap<String, OtlpExporter>,
    ingestion_slots: Arc<Semaphore>,
    query_slots: Semaphore,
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

    fn malformed(error: impl fmt::Display) -> Self {
        let problem = excerpt(&error.to_string()).unwrap_or_default();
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
        let [ingestion_slots, query_slots] = [(); 2].map(|()| Semaphore::new(NonZero::<usize>::from(limits.requests).get()));
        let [waiting, duration] = [(); 2].map(|()| Family::<_, _, fn() -> _>::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16))));
        let ([accepted, rejected], refused, destinations) = ([(); 2].map(|()| Family::default()), Family::default(), destinations.into_iter().collect());
        Self(Arc::new(ReceiverState { store, limits, destinations, ingestion_slots: Arc::new(ingestion_slots), query_slots, accepted, rejected, refused, waiting, duration }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        let (receiver, own) = (self.clone(), listener.local_addr()?);
        let is_near = own.ip().is_loopback() || own.ip().is_unspecified();
        let local_address = own.ip().to_string();
        let is_named = |endpoint: &Url| endpoint.host_str().is_some_and(|host| host.trim_matches(['[', ']']) == local_address);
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
        let (stop, stopped) = oneshot::channel::<()>();
        let (ended, ()) = join(serving.inspect(move |_| drop(stop)), receiver.forward(stopped.map(drop))).await;
        ended.map_err(io::Error::other)?;
        receiver.0.ingestion_slots.acquire_many(requests).await.map(drop).map_err(io::Error::other)
    }

    pub async fn forward(&self, shutdown: impl Future<Output = ()> + Send) {
        let (running, mut stopped) = watch::channel(());
        let deliveries = join_all(self.0.destinations.iter().map(|(destination, exporter)| self.0.forward(destination, exporter, stopped.clone())));
        let expiry = async {
            let delay = self.0.limits.delivery_interval.max(Duration::from_secs(1));
            while stopped.has_changed().is_ok() {
                if let Err(error) = self.0.store.expire(Timestamp::now()).await {
                    tracing::error!(error = %Report::new(error), "Could not expire older telemetry");
                }
                _ = timeout(delay, stopped.changed()).await;
            }
        };
        if let Either::Left(((), active)) = select(pin!(shutdown), pin!(join(deliveries, expiry))).await {
            drop(running);
            drop(timeout(self.0.limits.timeout, active).await);
        }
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

impl ReceiverState {
    async fn forward(&self, destination: &str, exporter: &OtlpExporter, mut stopped: watch::Receiver<()>) {
        while stopped.has_changed().is_ok() {
            match self.store.deliver_while(exporter, destination, Timestamp::now(), &|| stopped.has_changed().is_ok()).await {
                Ok(export) => {
                    export.warnings.iter().for_each(|warning| tracing::warn!(destination, %warning, "Destination accepted OTLP telemetry with a warning"));
                    export.refused.iter().for_each(|lost| tracing::error!(destination, signal = %lost.signal, records = lost.records, reason = %lost.reason, "Destination refused OTLP telemetry"));
                    export.failures.iter().for_each(|failure| tracing::warn!(destination, signal = %failure.signal, error = %Report::new(&failure.error), "OTLP telemetry waits for its destination"));
                    if export.pending > 0 && export.failures.is_empty() && (export.accepted > 0 || !export.refused.is_empty()) {
                        continue;
                    }
                }
                Err(error) => tracing::error!(destination, error = %Report::new(error), "Could not read the OTLP telemetry owed to a destination"),
            }
            _ = timeout(self.limits.delivery_interval, stopped.changed()).await;
        }
    }
}

// --- [QUERIES]

async fn exposition(State(receiver): State<Arc<ReceiverState>>) -> Result<impl IntoResponse, StatusCode> {
    let (mut body, mut registry) = (String::new(), Registry::with_prefix("otlp_receiver"));
    registry.register("accepted_records", "Metric points, log records or spans accepted into storage", receiver.accepted.clone());
    registry.register("rejected_records", "Metric points, log records or spans that could not be read in an accepted batch", receiver.rejected.clone());
    registry.register("refused_batches", "Batches refused before storage, by reason", receiver.refused.clone());
    registry.register_with_unit("wait", "Time a batch waited for its turn", Unit::Seconds, receiver.waiting.clone());
    registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, receiver.duration.clone());
    let [pending, bytes] = core::array::from_fn(|_| Family::<[(&str, String); 2], Gauge>::default());
    let [dropped, refused] = core::array::from_fn(|_| Family::<[(&str, String); 2], Counter>::default());
    let query = Query { limit: Some(NonZero::<u32>::MAX), ..Query::default() };
    for queue in receiver.store.exports(&query, Timestamp::now()).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?.records {
        let labels = [("destination", queue.destination), ("signal", queue.signal.to_string())];
        pending.get_or_create(&labels).set(queue.pending.cast_signed());
        bytes.get_or_create(&labels).set(queue.bytes.cast_signed());
        dropped.get_or_create(&labels).inc_by(queue.dropped);
        refused.get_or_create(&labels).inc_by(queue.refused);
    }
    registry.register("pending_batches", "Batches waiting for export", pending);
    registry.register_with_unit("pending", "Compressed payload awaiting export", Unit::Bytes, bytes);
    registry.register("dropped_batches", "Batches dropped before export by retention or backlog limits", dropped);
    registry.register("export_refused_batches", "Batches a destination refused in full or in part", refused);
    prometheus_text::encode(&mut body, &registry).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(([(CONTENT_TYPE, prometheus_text::CONTENT_TYPE)], body))
}

impl QueryKind {
    pub async fn fetch(self, client: &reqwest::Client, endpoint: &Url, query: &Query, limits: Limits) -> Result<QueryResult, StoreError> {
        let mut address = endpoint.clone();
        address.set_path(&format!("{}/query/{self}", address.path().trim_end_matches('/')));
        let transport = |source: reqwest::Error| StoreError::Receiver(source.without_url().into());
        let response = client.get(address).query(query).timeout(limits.timeout).send().await.map_err(transport)?;
        let status = response.status();
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            response.error_for_status_ref().map_err(transport)?;
        }
        let bytes = Limited::new(reqwest::Body::from(response), limits.body_bytes.get() as usize).collect().await.map_err(StoreError::Receiver)?.to_bytes();
        status.is_success().then_some(()).ok_or_else(|| StoreError::Query(format!("{status}: {}", String::from_utf8_lossy(&bytes))))?;
        match self {
            Self::Batches => read_json(&bytes).map(QueryResult::Batches),
            Self::Errors => read_json(&bytes).map(QueryResult::Errors),
            Self::Exports => read_json(&bytes).map(QueryResult::Exports),
            Self::Routes => read_json(&bytes).map(QueryResult::Routes),
            Self::Series => read_json(&bytes).map(QueryResult::Series),
            Self::Services => read_json(&bytes).map(QueryResult::Services),
        }
        .map_err(|source| StoreError::Receiver(source.into()))
    }
}

async fn run_query(State(receiver): State<Arc<ReceiverState>>, Path(kind): Path<QueryKind>, extract::Query(query): extract::Query<Query>) -> Result<axum::Json<QueryResult>, (StatusCode, String)> {
    let search = async {
        let _slot = receiver.query_slots.acquire().await;
        receiver.store.search(kind, &query, Timestamp::now()).await
    };
    let found = timeout(receiver.limits.timeout, search).await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "The query did not finish in time. Narrow its period or filters".to_owned()))?;
    found.map(axum::Json).map_err(|error| {
        let status = if matches!(error, StoreError::Query(_)) { StatusCode::BAD_REQUEST } else { StatusCode::INTERNAL_SERVER_ERROR };
        (status, Report::new(&error).to_string())
    })
}

// --- [INGESTION]

async fn receive(State(receiver): State<Arc<ReceiverState>>, signal: Signal, request: Request) -> Response {
    let (started, (head, mut body)) = (Instant::now(), request.into_parts());
    let (limits, label) = (receiver.limits, ("signal", signal.into()));
    let identity = head.headers.get(BATCH_ID).and_then(|header| header.to_str().ok()?.parse::<Uuid>().ok());
    let time = |name| Timestamp::from_nanosecond(head.headers.get(name)?.to_str().ok()?.parse().ok()?).ok();
    let history = time(HISTORY_TIME);
    let origin = identity.and_then(|_| time(BATCH_TIME));
    let is_grpc = head.uri.path() == signal.grpc_path();
    let protocol = Protocol::from_headers(&head.headers).filter(|stated| (*stated == Protocol::Grpc) == is_grpc);
    let coding = match head.headers.get(if is_grpc { "grpc-encoding" } else { "content-encoding" }).map(HeaderValue::as_bytes) {
        None | Some(b"identity") => Some(None),
        Some(b"gzip") => Some(Some(CompressionEncoding::Gzip)),
        Some(_) => None,
    };
    let ingested = async {
        let (protocol, coding) = protocol.zip(coding).ok_or_else(|| Refusal::new("format", Code::Unimplemented, "Expected OTLP in protobuf or JSON, plain or packed with gzip"))?;
        let (limit, late) = (limits.body_bytes, |_| Refusal::new("time", Code::Unavailable, "Timed out receiving and storing OTLP telemetry"));
        let oversized = move || Refusal::new("size", Code::ResourceExhausted, format!("Expected at most {limit} bytes, packed and unpacked"));
        let turn = timeout(limits.remaining(started), Arc::clone(&receiver.ingestion_slots).acquire_owned()).await;
        let slot = turn.ok().and_then(Result::ok).ok_or_else(|| Refusal::new("capacity", Code::Unavailable, "Telemetry receiver is busy"))?;
        receiver.waiting.get_or_create(&[label]).observe(started.elapsed().as_secs_f64());
        let arriving = async {
            match protocol {
                Protocol::Grpc =>
                    decode_grpc_message(mem::take(&mut body), coding, limit.get() as usize).await.map_err(|refused| refused.map_or_else(oversized, |status| Refusal::malformed(status.message()))),
                Protocol::HttpProtobuf | Protocol::HttpJson => Limited::new(&mut body, limit.get() as usize)
                    .collect()
                    .await
                    .map(Collected::to_bytes)
                    .map_err(|error| if error.is::<LengthLimitError>() { oversized() } else { Refusal::new("interrupted", Code::Unavailable, "Request ended before its body") }),
            }
        };
        let arrived = timeout(limits.remaining(started), arriving).await.map_err(late)??;
        let shared = Arc::clone(&receiver);
        let stored = spawn_blocking(move || -> Result<Option<PartialSuccess>, Refusal> {
            let _slot = slot;
            let plain = match coding {
                Some(_) if protocol != Protocol::Grpc => read(MultiGzDecoder::new(&*arrived).take(u64::from(limit.get()) + 1)).map_err(Refusal::malformed)?.into(),
                _ => arrived,
            };
            (plain.len() <= limit.get() as usize).ok_or_else(oversized)?;
            let (batch, message, partial) = decode_batch(signal, protocol, plain).map_err(Refusal::malformed)?;
            let owed = shared.destinations.keys().filter(|_| history.is_none()).map(String::as_str).collect::<Vec<_>>();
            let receipt = Receipt::Forwarded { identity, origin, history };
            let record = async { timeout(limits.remaining(started), shared.store.record_encoded(&batch, message, Timestamp::now(), receipt, &owed)).await };
            Handle::current().block_on(record).map_err(late)?.map_err(|error| match error {
                StoreError::Oversized { .. } => Refusal::new("size", Code::ResourceExhausted, error.to_string()),
                error => Refusal::unstored(error),
            })?;
            shared.accepted.get_or_create(&[label]).inc_by(batch.record_count() as u64);
            shared.rejected.get_or_create(&[label]).inc_by(partial.as_ref().map_or(0, |held| held.rejected.cast_unsigned()));
            Ok(partial)
        });
        stored.await.map_err(Refusal::unstored)?
    };
    let outcome = ingested.await;
    match &outcome {
        Ok(_) => receiver.duration.get_or_create(&[label]).observe(started.elapsed().as_secs_f64()),
        Err(Refusal { reason, .. }) => {
            receiver.refused.get_or_create(&[label, ("reason", *reason)]).inc();
            let unread = body.into_data_stream().try_for_each(|_| future::ready(Ok(())));
            drop(timeout(limits.remaining(started), unread).await);
        }
    }
    answer(signal, protocol.unwrap_or_default(), outcome)
}

fn answer(signal: Signal, protocol: Protocol, outcome: Result<Option<PartialSuccess>, Refusal>) -> Response {
    let media = [(CONTENT_TYPE, protocol.content_type())];
    match (outcome, protocol) {
        (Ok(partial), Protocol::Grpc) => {
            let message = stream::iter([Ok::<_, Status>(encode_response(signal, protocol, partial))]);
            (media, Body::new(EncodeBody::new_server(GrpcBytesCodec, message, None, SingleMessageCompressionOverride::Disable, None))).into_response()
        }
        (Ok(partial), Protocol::HttpProtobuf | Protocol::HttpJson) => (media, encode_response(signal, protocol, partial)).into_response(),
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
