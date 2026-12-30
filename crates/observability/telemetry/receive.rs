use core::{error::Error, future, mem, num::NonZero, time::Duration};
use std::io;
use std::{error::Report, sync::Arc};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::serve::Listener;
use axum::{Router, body::Body, routing::post};
use flate2::bufread::MultiGzDecoder;
use futures::{TryStreamExt, stream};
use http_body_util::{BodyExt, Collected, LengthLimitError, Limited};
use prost::bytes::Bytes;
use strum::VariantArray;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinError, spawn_blocking};
use tokio::time::{Instant, timeout_at};
use tokio::{net::TcpListener, spawn};
use tonic::codec::CompressionEncoding;
use tonic::{Code, Status, service::Routes, transport::Server};
use tonic_types::{BadRequest, StatusExt};

use self::meters::Meters;
use self::repair::decode_batch;
use self::replies::{Envelope, reply};
use crate::protocol::encoding::{excerpt, read};
use crate::protocol::messages::decode_grpc_message;
use crate::{Acceptance, Batch, Payload, Protocol, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod meters;
mod repair;
mod replies;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SINKS]

#[derive(Debug)]
pub struct Arrival {
    pub batch: Batch,
    pub payload: Payload,
}

pub trait Sink: Send + Sync + 'static {
    fn accept(&self, arrival: Arrival) -> impl Future<Output = Result<Acceptance, Refusal>> + Send;
}

// --- [REFUSALS]

#[derive(Debug, thiserror::Error, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
#[non_exhaustive]
pub enum Refusal {
    #[error("Expected OTLP in protobuf or JSON, plain or packed with gzip")]
    Format,
    #[error("Expected at most {limit} bytes")]
    Size { limit: u64 },
    #[error("{0}")]
    Content(String),
    #[error("Request ended before its body")]
    Interrupted,
    #[error("Telemetry receiver is busy")]
    Capacity,
    #[error("Timed out receiving and storing OTLP telemetry")]
    Time,
    #[error("Could not store OTLP telemetry")]
    Storage(#[source] Box<dyn Error + Send + Sync>),
}

impl From<JoinError> for Refusal {
    fn from(stopped: JoinError) -> Self { Self::Storage(stopped.into()) }
}

impl Refusal {
    fn malformed(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self::Content(excerpt(&source.into().to_string()).unwrap_or_default()) }

    const fn codes(&self) -> (Code, StatusCode) {
        match self {
            Self::Format => (Code::Unimplemented, StatusCode::UNSUPPORTED_MEDIA_TYPE),
            Self::Size { .. } => (Code::ResourceExhausted, StatusCode::PAYLOAD_TOO_LARGE),
            Self::Content(_) => (Code::InvalidArgument, StatusCode::BAD_REQUEST),
            Self::Interrupted | Self::Capacity | Self::Time | Self::Storage(_) => (Code::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    fn status(&self) -> Status {
        let details = self.problem().map(|problem| BadRequest::with_violation("", problem).into());
        Status::with_error_details_vec(self.codes().0, self.to_string(), details)
    }

    fn problem(&self) -> Option<&str> { if let Self::Content(problem) = self { Some(problem) } else { None } }
}

// --- [RECEIVERS]

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub body_bytes: NonZero<u32> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub requests: NonZero<u16> = const { NonZero::new(8).unwrap() },
    pub timeout: Duration = Duration::from_secs(10),
}

#[derive(Debug)]
pub struct OtlpReceiver<S> {
    sink: Arc<S>,
    limits: Limits,
    slots: Arc<Semaphore>,
    meters: Meters,
}

impl<S> Clone for OtlpReceiver<S> {
    fn clone(&self) -> Self { Self { sink: Arc::clone(&self.sink), limits: self.limits, slots: Arc::clone(&self.slots), meters: self.meters.clone() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<S: Sink> OtlpReceiver<S> {
    #[must_use]
    pub fn new(sink: S, limits: Limits) -> Self { Self { sink: Arc::new(sink), limits, slots: Arc::new(Semaphore::new(NonZero::<usize>::from(limits.requests).get())), meters: Meters::default() } }

    pub fn router(self) -> Router {
        let routes = Signal::VARIANTS.iter().fold(Router::new(), |routes, &signal| {
            let handler = move |State(receiver): State<Self>, request: Request| receiver.receive(signal, request);
            routes.route(&format!("/v1/{signal}"), post(handler)).route(signal.grpc_path(), post(handler))
        });
        routes.with_state(self)
    }

    pub async fn finish(&self) { drop(self.slots.acquire_many(NonZero::<u32>::from(self.limits.requests).get()).await); }

    #[must_use]
    pub fn metrics(&self) -> String { self.meters.exposition() }

    // --- [INGESTION]

    async fn receive(self, signal: Signal, request: Request) -> Response {
        let (started, (head, mut body)) = (Instant::now(), request.into_parts());
        let deadline = started + self.limits.timeout.min(Duration::from_hours(24));
        let envelope = Envelope::read(signal, &head);
        let protocol = envelope.as_ref().map_or_else(|refused| *refused, |envelope| envelope.protocol);
        let ingesting = async {
            let envelope = envelope.map_err(|_| Refusal::Format)?;
            let slot = timeout_at(deadline, Arc::clone(&self.slots).acquire_owned()).await.ok().and_then(Result::ok).ok_or(Refusal::Capacity)?;
            self.meters.waited(signal, started.elapsed());
            let message = timeout_at(deadline, envelope.message(&mut body, self.limits.body_bytes)).await.map_err(|_| Refusal::Time)??;
            spawn(self.clone().store(envelope, message, deadline, slot)).await?
        };
        let outcome = ingesting.await;
        match &outcome {
            Ok(_) => self.meters.finished(signal, started.elapsed()),
            Err(refusal) => {
                self.meters.refused(signal, refusal.into());
                if let Refusal::Storage(source) = refusal {
                    tracing::error!(error = %Report::new(&**source), "Could not store OTLP telemetry");
                }
                let unread = body.into_data_stream().try_for_each(|_| future::ready(Ok(())));
                drop(timeout_at(deadline, unread).await);
            }
        }
        reply(signal, protocol, outcome)
    }

    async fn store(self, envelope: Envelope, message: Bytes, deadline: Instant, slot: OwnedSemaphorePermit) -> Result<Acceptance, Refusal> {
        let (limit, signal) = (self.limits.body_bytes, envelope.signal);
        let (arrival, decoded) = spawn_blocking(move || envelope.decode(message, limit)).await??;
        let records = arrival.batch.record_count() as u64;
        let Acceptance { store, rejected, message } = timeout_at(deadline, self.sink.accept(arrival)).await.map_err(|_| Refusal::Time)??;
        let acceptance = Acceptance { store, rejected: decoded.rejected + rejected, message: decoded.message.or(message) };
        self.meters.accepted(signal, records.saturating_sub(rejected), acceptance.rejected);
        drop(slot);
        Ok(acceptance)
    }
}

impl Envelope {
    async fn message(&self, body: &mut Body, limit: NonZero<u32>) -> Result<Bytes, Refusal> {
        let size = Refusal::Size { limit: limit.get().into() };
        match self.protocol {
            Protocol::Grpc => {
                let coding = self.is_compressed.then_some(CompressionEncoding::Gzip);
                let message = decode_grpc_message(mem::take(body), coding, limit.get() as usize).await;
                message.map_err(|refused| refused.map_or(size, |status| Refusal::malformed(status.message())))
            }
            Protocol::HttpProtobuf | Protocol::HttpJson => {
                let message = Limited::new(body, limit.get() as usize).collect().await.map(Collected::to_bytes);
                message.map_err(|error| if error.is::<LengthLimitError>() { size } else { Refusal::Interrupted })
            }
        }
    }

    fn decode(self, message: Bytes, limit: NonZero<u32>) -> Result<(Arrival, Acceptance), Refusal> {
        let limit = NonZero::<u64>::from(limit).get();
        let is_packed = self.is_compressed && self.protocol != Protocol::Grpc;
        let plain = if is_packed { read(io::Read::take(MultiGzDecoder::new(&*message), limit + 1)).map_err(Refusal::malformed)?.into() } else { message };
        (plain.len() as u64 <= limit).ok_or(Refusal::Size { limit })?;
        let (batch, protobuf, decoded) = decode_batch(self.signal, self.protocol, plain).map_err(Refusal::malformed)?;
        Ok((Arrival { batch, payload: Payload { signal: self.signal, protobuf, provenance: self.provenance } }, decoded))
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
