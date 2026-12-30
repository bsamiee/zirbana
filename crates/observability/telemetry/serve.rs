use core::{net::SocketAddr, num::NonZero, pin::pin, time::Duration};
use std::{collections::BTreeMap, error::Report, io, sync::Arc};

use axum::extract::State;
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::response::IntoResponse;
use axum::{Router, routing::get};
use futures::FutureExt;
use futures::future::{Either, join, join_all, select};
use jiff::Timestamp;
use prometheus_client::encoding::prometheus_text;
use prometheus_client::metrics::{counter::Counter, family::Family, gauge::Gauge};
use prometheus_client::registry::{Registry, Unit};
use reqwest::Url;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::{net::TcpListener, time::timeout};

use crate::protocol::is_loopback;
use crate::receive::{self, Arrival, Limits, OtlpReceiver, Refusal, Sink};
use crate::storage::{QueueQuery, Queues, Receipt, StoreError};
use crate::{Acceptance, OtlpExporter, Payload, Protocol, Provenance, TelemetryStore};

// --- [MODULES] -------------------------------------------------------------------------

mod queries;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Forwarding {
    pub destinations: BTreeMap<String, OtlpExporter>,
    pub interval: Duration = Self::INTERVAL,
}

impl Forwarding {
    pub const INTERVAL: Duration = Duration::from_secs(5);
}

#[derive(Debug, Clone)]
pub struct TelemetryServer(Arc<ServerState>);

#[derive(Debug)]
struct ServerState {
    store: TelemetryStore,
    limits: Limits,
    forwarding: Arc<Forwarding>,
    receiver: OtlpReceiver<Ingestion>,
    query_slots: Semaphore,
    stopping: watch::Sender<bool>,
}

#[derive(Debug)]
struct Ingestion {
    store: TelemetryStore,
    forwarding: Arc<Forwarding>,
}

impl Ingestion {
    fn owed(&self, Provenance { identity, history }: Provenance) -> Vec<&str> {
        let is_owed = |exporter: &OtlpExporter| history.is_none() && (identity.is_none() || !exporter.identifies_batches());
        self.forwarding.destinations.iter().filter(|(_, exporter)| is_owed(exporter)).map(|(destination, _)| destination.as_str()).collect()
    }
}

impl Sink for Ingestion {
    async fn accept(&self, Arrival { batch, payload: Payload { protobuf, provenance, .. } }: Arrival) -> Result<Acceptance, Refusal> {
        let (now, Provenance { identity, history }) = (Timestamp::now(), provenance);
        let receipt = Receipt {
            identity: identity.map(|identity| identity.id),
            received: history.map_or(now, |received| received.min(now)),
            origin: identity.map(|identity| identity.recorded).or(history).unwrap_or(now),
            ..
        };
        self.store.record_encoded(&batch, protobuf, now, receipt, &self.owed(provenance)).await.map_err(|error| match error {
            StoreError::Oversized { limit, .. } => Refusal::Size { limit },
            error => Refusal::Storage(error.into()),
        })?;
        Ok(Acceptance { store: self.store.identity().await.ok(), ..Acceptance::default() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryServer {
    pub const PORT: NonZero<u16> = Protocol::HttpProtobuf.port();

    #[must_use]
    pub fn new(store: TelemetryStore, limits: Limits, forwarding: Forwarding) -> Self {
        let forwarding = Arc::new(forwarding);
        let receiver = OtlpReceiver::new(Ingestion { store: store.clone(), forwarding: Arc::clone(&forwarding) }, limits);
        let query_slots = Semaphore::new(NonZero::<usize>::from(limits.requests).get());
        Self(Arc::new(ServerState { store, limits, forwarding, receiver, query_slots, stopping: watch::Sender::new(false) }))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        self.0.forwarding.refuse_loop(listener.local_addr()?)?;
        let stopping = self.0.stopping.clone();
        let shutdown = shutdown.map(move |()| _ = stopping.send_replace(true));
        let (stop, stopped) = oneshot::channel::<()>();
        let serving = receive::serve(listener, self.clone().router(), self.0.limits, shutdown).inspect(move |_| drop(stop));
        let (ended, ()) = join(serving, self.forward(stopped.map(drop))).await;
        self.0.receiver.finish().await;
        ended
    }

    pub fn router(self) -> Router {
        let routes = queries::routes().route("/metrics", get(exposition));
        #[cfg(feature = "viewer")]
        let routes = routes.route("/", get(async || axum::response::Html(include_str!("viewer.html"))));
        let receiver = self.0.receiver.clone().router();
        routes.with_state(self.0).merge(receiver)
    }

    pub async fn forward(&self, shutdown: impl Future<Output = ()> + Send) {
        let (running, mut stopped) = watch::channel(());
        let deliveries = join_all(self.0.forwarding.destinations.iter().map(|(destination, exporter)| self.0.forward(destination, exporter, stopped.clone())));
        let expiry = async {
            let delay = self.0.forwarding.interval.max(Duration::from_secs(1));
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
}

// --- [FORWARDING]

impl Forwarding {
    fn refuse_loop(&self, own: SocketAddr) -> io::Result<()> {
        let (is_near, address) = (own.ip().is_loopback() || own.ip().is_unspecified(), own.ip().to_string());
        let is_named = |endpoint: &Url| endpoint.host_str().is_some_and(|host| host.trim_matches(['[', ']']) == address);
        let is_own = |endpoint: &Url| endpoint.port_or_known_default() == Some(own.port()) && (is_near && is_loopback(endpoint) || is_named(endpoint));
        let looped = self.destinations.iter().find(|(_, exporter)| exporter.endpoints().any(is_own));
        looped.map_or(Ok(()), |(destination, _)| Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the endpoint of {destination} is this receiver itself, at {own}"))))
    }
}

impl ServerState {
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
            _ = timeout(self.forwarding.interval, stopped.changed()).await;
        }
    }
}

// --- [METRICS]

async fn exposition(State(server): State<Arc<ServerState>>) -> Result<impl IntoResponse, StatusCode> {
    let [pending, bytes] = core::array::from_fn(|_| Family::<[(&str, String); 2], Gauge>::default());
    let [dropped, refused] = core::array::from_fn(|_| Family::<[(&str, String); 2], Counter>::default());
    let Queues(queues) = server.store.read(&QueueQuery::default(), Timestamp::now()).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    for queue in queues {
        let labels = [("destination", queue.destination), ("signal", queue.signal.to_string())];
        pending.get_or_create(&labels).set(queue.pending.cast_signed());
        bytes.get_or_create(&labels).set(queue.bytes.cast_signed());
        dropped.get_or_create(&labels).inc_by(queue.dropped);
        refused.get_or_create(&labels).inc_by(queue.refused);
    }
    let mut registry = Registry::with_prefix("otlp_receiver");
    registry.register("pending_batches", "Batches waiting for export", pending);
    registry.register_with_unit("pending", "Compressed payload awaiting export", Unit::Bytes, bytes);
    registry.register("dropped_batches", "Batches dropped before export by retention or backlog limits", dropped);
    registry.register("export_refused_batches", "Batches a destination refused in full or in part", refused);
    let mut body = server.receiver.metrics();
    prometheus_text::encode(&mut body, &registry).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(([(CONTENT_TYPE, prometheus_text::CONTENT_TYPE)], body))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::queries::fetch;
