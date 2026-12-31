use core::{future, num::NonZero, time::Duration};
use std::io;
use std::{error::Report, sync::Arc};

use axum::extract::{Request, State};
use axum::http::HeaderValue;
use axum::response::Response;
use axum::serve::Listener;
use axum::{Router, routing::post};
use futures::{TryStreamExt, stream};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use prometheus_client::encoding::prometheus_text;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::metrics::{counter::Counter, family::Family};
use prometheus_client::registry::{Registry, Unit};
use strum::VariantArray;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout_at};
use tokio::{net::TcpListener, spawn};
use tonic::{service::Routes, transport::Server};

use self::repair::decode_batch;
use self::replies::reply;
use crate::protocol::{encoding::read_json, exchange::PROVENANCE};
use crate::{Acceptance, Batch, Payload, Protocol, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod repair;
mod replies;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SINKS]

pub trait Sink: Send + Sync + 'static {
    fn accept(&self, batch: Batch, payload: Payload) -> impl Future<Output = Result<Acceptance, Refusal>> + Send;
}

// --- [RECEIVERS]

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub body_bytes: NonZero<u64> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub requests: NonZero<u16> = const { NonZero::new(8).unwrap() },
    pub timeout: Duration = Duration::from_secs(10),
}

#[derive(Debug)]
pub struct OtlpReceiver<S> {
    pub(crate) sink: Arc<S>,
    pub(crate) limits: Limits,
    slots: Arc<Semaphore>,
    meters: Arc<Meters>,
}

impl<S> Clone for OtlpReceiver<S> {
    fn clone(&self) -> Self { Self { sink: Arc::clone(&self.sink), limits: self.limits, slots: Arc::clone(&self.slots), meters: Arc::clone(&self.meters) } }
}

#[derive(Debug)]
struct Meters {
    accepted: Family<[(&'static str, &'static str); 1], Counter>,
    rejected: Family<[(&'static str, &'static str); 1], Counter>,
    refused: Family<[(&'static str, &'static str); 2], Counter>,
    waiting: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
    duration: Family<[(&'static str, &'static str); 1], Histogram, fn() -> Histogram>,
}

impl Default for Meters {
    fn default() -> Self {
        let [waiting, duration] = [(); 2].map(|()| Family::<_, _, fn() -> _>::new_with_constructor(|| Histogram::new(exponential_buckets(0.001, 2.0, 16))));
        Self { accepted: Family::default(), rejected: Family::default(), refused: Family::default(), waiting, duration }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<S: Sink> OtlpReceiver<S> {
    pub fn new(sink: S, limits: Limits) -> Self { Self { sink: Arc::new(sink), limits, slots: Arc::new(Semaphore::new(NonZero::<usize>::from(limits.requests).get())), meters: Arc::default() } }

    pub fn router(self) -> Router {
        let routes = Signal::VARIANTS.iter().flat_map(|&signal| [Protocol::Grpc, Protocol::HttpProtobuf].map(|protocol| (signal, protocol))).fold(Router::new(), |routes, (signal, protocol)| {
            let handler = move |State(receiver): State<Self>, request: Request| receiver.receive(signal, protocol, request);
            routes.route(&protocol.path(signal), post(handler))
        });
        routes.with_state(self)
    }

    pub async fn finish(&self) { drop(self.slots.acquire_many(NonZero::<u32>::from(self.limits.requests).get()).await); }

    pub fn metrics(&self) -> String {
        let mut text = String::new();
        prometheus_text::encode(&mut text, &self.registry()).map_or_default(|()| text)
    }

    pub(crate) fn registry(&self) -> Registry {
        let Meters { accepted, rejected, refused, waiting, duration } = &*self.meters;
        let mut registry = Registry::with_prefix("otlp_receiver");
        registry.register("accepted_records", "Metric points, log records or spans the sink accepted", accepted.clone());
        registry.register("rejected_records", "Metric points, log records or spans that could not be read in an accepted batch", rejected.clone());
        registry.register("refused_batches", "Batches refused before storage, by reason", refused.clone());
        registry.register_with_unit("wait", "Time a batch waited for its turn", Unit::Seconds, waiting.clone());
        registry.register_with_unit("ingest_duration", "Time to receive, decode and retain an accepted batch", Unit::Seconds, duration.clone());
        registry
    }

    async fn receive(self, signal: Signal, served: Protocol, request: Request) -> Response {
        let (started, (head, mut body)) = (Instant::now(), request.into_parts());
        let (deadline, limit) = (started + self.limits.timeout.min(Duration::from_hours(24)), self.limits.body_bytes.get());
        let (label, headers) = (("signal", signal.into()), head.headers);
        let stated = Protocol::from_headers(&headers).filter(|stated| (*stated == Protocol::Grpc) == (served == Protocol::Grpc));
        let is_compressed = match headers.get(served.encoding()).map(HeaderValue::as_bytes) {
            None | Some(b"identity") => Some(false),
            Some(b"gzip") => Some(true),
            Some(_) => None,
        };
        let ingesting = async {
            let (protocol, is_compressed) = stated.zip(is_compressed).ok_or(Refusal::Format)?;
            let provenance = headers.get(PROVENANCE).map(|stated| read_json(stated.as_bytes())).transpose().map_err(|error| Refusal::malformed(format!("{PROVENANCE}: {error}")))?;
            let slot = timeout_at(deadline, Arc::clone(&self.slots).acquire_owned()).await.ok().and_then(Result::ok).ok_or(Refusal::Capacity)?;
            self.meters.waiting.get_or_create(&[label]).observe(started.elapsed().as_secs_f64());
            let whole = usize::try_from(limit).unwrap_or(usize::MAX).saturating_add(Protocol::PREFIX_BYTES);
            let message = timeout_at(deadline, Limited::new(&mut body, whole).collect()).await.map_err(|_| Refusal::Time)?;
            let message = message.map_err(|error| if error.is::<LengthLimitError>() { Refusal::Size { limit } } else { Refusal::Interrupted })?.to_bytes();
            let decoding = move || {
                let plain = protocol.unpack(message, is_compressed, limit).map_err(Refusal::malformed)?.ok_or(Refusal::Size { limit })?;
                let (batch, protobuf, decoded) = decode_batch(signal, protocol, plain).map_err(Refusal::malformed)?;
                Ok::<_, Refusal>((batch, Payload { signal, protobuf, provenance }, decoded))
            };
            let receiver = self.clone();
            let storing = spawn(async move {
                let (batch, payload, decoded) = spawn_blocking(decoding).await??;
                let records = batch.record_count() as u64;
                let Acceptance { store, rejected, message } = timeout_at(deadline, receiver.sink.accept(batch, payload)).await.map_err(|_| Refusal::Time)??;
                let acceptance = Acceptance { store, rejected: decoded.rejected + rejected, message: decoded.message.or(message) };
                receiver.meters.accepted.get_or_create(&[label]).inc_by(records.saturating_sub(rejected));
                receiver.meters.rejected.get_or_create(&[label]).inc_by(acceptance.rejected);
                drop(slot);
                Ok::<_, Refusal>(acceptance)
            });
            storing.await?
        };
        let outcome = ingesting.await;
        match &outcome {
            Ok(_) => self.meters.duration.get_or_create(&[label]).observe(started.elapsed().as_secs_f64()),
            Err(refusal) => {
                self.meters.refused.get_or_create(&[label, ("reason", refusal.into())]).inc();
                if let Refusal::Storage(source) = refusal {
                    tracing::error!(error = %Report::new(&**source), "Could not store OTLP telemetry");
                }
                let unread = body.into_data_stream().try_for_each(|_| future::ready(Ok(())));
                drop(timeout_at(deadline, unread).await);
            }
        }
        reply(signal, stated.unwrap_or_default(), outcome)
    }
}

// --- [SERVING]

pub async fn serve(listener: TcpListener, router: Router, limits: Limits, shutdown: impl Future<Output = ()> + Send) -> io::Result<()> {
    let connections = stream::unfold(listener, async |mut listener: TcpListener| {
        let (connection, _) = Listener::accept(&mut listener).await;
        Some((Ok::<_, !>(connection), listener))
    });
    let server = Server::builder().accept_http1(true).max_concurrent_streams(NonZero::<u32>::from(limits.requests).get());
    let server = server.initial_connection_window_size(i32::MAX.cast_unsigned()).http2_keepalive_interval(Some(limits.timeout));
    server.serve_with_incoming_shutdown(Routes::from(router), connections, shutdown).await.map_err(io::Error::other)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::replies::Refusal;
