use core::{net::SocketAddr, num::NonZero, pin::pin, time::Duration};
use std::{collections::BTreeMap, error::Report, io};

use axum::extract::State;
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::response::{Html, IntoResponse};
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
use crate::storage::{Query, QueueFilter, Receipt, StoreError};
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
pub struct TelemetryServer(OtlpReceiver<Service>);

#[derive(Debug)]
struct Service {
    store: TelemetryStore,
    forwarding: Forwarding,
    query_slots: Semaphore,
    stopping: watch::Sender<bool>,
}

impl Service {
    fn owed(&self, Provenance { identity, history }: Provenance) -> Vec<&str> {
        let is_owed = |exporter: &OtlpExporter| history.is_none() && (identity.is_none() || !exporter.identifies_batches());
        self.forwarding.destinations.iter().filter(|(_, exporter)| is_owed(exporter)).map(|(destination, _)| destination.as_str()).collect()
    }
}

impl Sink for Service {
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

    pub fn new(store: TelemetryStore, limits: Limits, forwarding: Forwarding) -> Self {
        let query_slots = Semaphore::new(NonZero::<usize>::from(limits.requests).get());
        Self(OtlpReceiver::new(Service { store, forwarding, query_slots, stopping: watch::Sender::new(false) }, limits))
    }

    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
        let OtlpReceiver { sink: service, limits, .. } = &self.0;
        service.forwarding.refuse_loop(listener.local_addr()?)?;
        let stopping = service.stopping.clone();
        let shutdown = shutdown.map(move |()| _ = stopping.send_replace(true));
        let (stop, stopped) = oneshot::channel::<()>();
        let serving = receive::serve(listener, self.clone().router(), *limits, shutdown).inspect(move |_| drop(stop));
        let (ended, ()) = join(serving, self.forward(stopped.map(drop))).await;
        self.0.finish().await;
        ended
    }

    pub fn router(self) -> Router {
        let receiver = self.0.clone().router();
        let page = async || Html(include_str!("viewer.html"));
        Router::new().route("/", get(page)).route("/query/{kind}", get(queries::answer)).route("/metrics", get(exposition)).with_state(self).merge(receiver)
    }

    pub async fn forward(&self, shutdown: impl Future<Output = ()> + Send) {
        let OtlpReceiver { sink: service, limits, .. } = &self.0;
        let (running, mut stopped) = watch::channel(());
        let deliveries = join_all(service.forwarding.destinations.iter().map(|(destination, exporter)| service.forward(destination, exporter, stopped.clone())));
        let expiry = async {
            let delay = service.forwarding.interval.max(Duration::from_secs(1));
            while stopped.has_changed().is_ok() {
                if let Err(error) = service.store.expire(Timestamp::now()).await {
                    tracing::error!(error = %Report::new(error), "Could not expire older telemetry");
                }
                _ = timeout(delay, stopped.changed()).await;
            }
        };
        if let Either::Left(((), active)) = select(pin!(shutdown), pin!(join(deliveries, expiry))).await {
            drop(running);
            drop(timeout(limits.timeout, active).await);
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

impl Service {
    async fn forward(&self, destination: &str, exporter: &OtlpExporter, mut stopped: watch::Receiver<()>) {
        while stopped.has_changed().is_ok() {
            match self.store.deliver_while(exporter, destination, Timestamp::now(), &|| stopped.has_changed().is_ok()).await {
                Ok(export) => {
                    export.warnings.iter().for_each(|warning| tracing::warn!(destination, %warning, "Destination accepted OTLP telemetry with a warning"));
                    export.refused.iter().for_each(|lost| tracing::error!(destination, signal = %lost.signal, records = lost.records, reason = %lost.reason, "Destination refused OTLP telemetry"));
                    export.failures.iter().for_each(|(signal, error)| tracing::warn!(destination, %signal, error = %Report::new(error), "OTLP telemetry waits for its destination"));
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

async fn exposition(State(TelemetryServer(receiver)): State<TelemetryServer>) -> Result<impl IntoResponse, StatusCode> {
    let [pending, bytes] = core::array::from_fn(|_| Family::<[(&str, String); 2], Gauge>::default());
    let [dropped, refused] = core::array::from_fn(|_| Family::<[(&str, String); 2], Counter>::default());
    for queue in receiver.sink.store.read(&Query::from(QueueFilter::default()), Timestamp::now()).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?.records {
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
    let mut body = receiver.metrics();
    prometheus_text::encode(&mut body, &registry).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(([(CONTENT_TYPE, prometheus_text::CONTENT_TYPE)], body))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::queries::fetch;
