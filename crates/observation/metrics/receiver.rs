use core::num::NonZero;
use core::time::Duration;
use std::io::{self, Read};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_ENCODING, CONTENT_TYPE};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use flate2::read::MultiGzDecoder;
use jiff::Timestamp;
use prost::Message;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;
use tonic::Code;
use tonic_types::Status;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use crate::error::HistoryError;
use crate::history::History;
use crate::otlp::{Batch, Encoding, Signal};

use crate::report::{Filter, View};

struct Receiver {
    registry: Registry,
    accepted: Family<[(&'static str, &'static str); 1], Counter>,
    refused: Family<[(&'static str, &'static str); 1], Counter>,
    evicted: Counter,
    history: History,
    limits: Limits,
    slots: Arc<Semaphore>,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub body_bytes: NonZero<u32>,
    pub requests: NonZero<u16>,
    pub body_timeout: Duration,
}

pub async fn serve(listener: TcpListener, history: History, limits: Limits, shutdown: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
    let mut registry = Registry::with_prefix("otlp_receiver");
    let accepted = Family::default();
    let refused = Family::default();
    let evicted = Counter::default();
    registry.register("accepted_records", "Metric points, log records or spans accepted into history", accepted.clone());
    registry.register("refused_batches", "Batches rejected before storage", refused.clone());
    registry.register("evicted_batches", "Batches removed from history by the retention policy", evicted.clone());
    let slots = Arc::new(Semaphore::new(usize::from(limits.requests.get())));
    let receiver = Arc::new(Receiver { history, limits, slots, registry, accepted, refused, evicted });
    let router = Router::new()
        .route("/", get(async || Html(include_str!("dashboard.html"))))
        .route("/metrics", get(scrape))
        .route("/query/{view}", get(query))
        .route("/v1/{signal}", post(receive))
        .layer(DefaultBodyLimit::max(limits.body_bytes.get() as usize))
        .with_state(receiver);
    axum::serve(listener, router).with_graceful_shutdown(shutdown).await
}

async fn scrape(State(receiver): State<Arc<Receiver>>) -> Result<Response, StatusCode> {
    let mut output = String::new();
    encode(&mut output, &receiver.registry).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(([(CONTENT_TYPE, "application/openmetrics-text; version=1.0.0; charset=utf-8")], output).into_response())
}

async fn query(State(receiver): State<Arc<Receiver>>, Path(view): Path<View>, Query(filter): Query<Filter>) -> Result<Response, (StatusCode, String)> {
    let _slot = receiver.slots.try_acquire().map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Observation server is busy".to_owned()))?;
    let page = filter.read(&receiver.history, view.signals(), Timestamp::now()).await.map_err(|error| {
        let status = match error {
            HistoryError::Times { .. } | HistoryError::Trace(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, error.to_string())
    })?;
    Ok(match view {
        View::All | View::Logs | View::Metrics | View::Traces => axum::Json(page).into_response(),
        View::Incidents => axum::Json(page.incidents()).into_response(),
        View::Services => axum::Json(page.services()).into_response(),
    })
}

async fn receive(State(receiver): State<Arc<Receiver>>, Path(signal): Path<Signal>, request: Request) -> Response {
    let labels = [("signal", signal.into())];
    let encoding = request.headers().get(CONTENT_TYPE).and_then(|header| header.to_str().ok()).and_then(Encoding::from_content_type);
    let stored = match encoding {
        Some(format) => store(&receiver, signal, request, format).await,
        None => Err(Rejection::media("Expected application/x-protobuf or application/json")),
    };
    let format = encoding.unwrap_or(Encoding::Protobuf);
    match stored {
        Ok((records, evicted)) => {
            receiver.accepted.get_or_create(&labels).inc_by(records);
            receiver.evicted.inc_by(evicted);
            let body = match format {
                Encoding::Protobuf => "",
                Encoding::Json => "{}",
            };
            ([(CONTENT_TYPE, format.content_type())], body).into_response()
        }
        Err(error) => {
            receiver.refused.get_or_create(&labels).inc();
            error.response(format)
        }
    }
}

async fn store(receiver: &Receiver, signal: Signal, request: Request, format: Encoding) -> Result<(u64, u64), Rejection> {
    let arrived = Timestamp::now();
    let slot = Arc::clone(&receiver.slots).try_acquire_owned().map_err(|_| Rejection::retry("Observation server is busy"))?;
    let encoding = request.headers().get(CONTENT_ENCODING);
    let compressed = match encoding.and_then(|header| header.to_str().ok()) {
        Some(value) if value.eq_ignore_ascii_case("gzip") => true,
        Some(value) if value.eq_ignore_ascii_case("identity") => false,
        None if encoding.is_none() => false,
        _ => return Err(Rejection::media("Expected gzip or identity content encoding")),
    };
    let encoded =
        tokio::time::timeout(receiver.limits.body_timeout, Bytes::from_request(request, receiver)).await.map_err(|_| Rejection::retry("Timed out reading the observation body"))?.map_err(|error| {
            match error.status() {
                StatusCode::PAYLOAD_TOO_LARGE => Rejection::size(error.body_text()),
                _ => Rejection::invalid(error.body_text()),
            }
        })?;
    let limit = receiver.limits.body_bytes.get();
    let (batch, _slot) = tokio::task::spawn_blocking(move || {
        let payload = match compressed {
            true => {
                let mut decoded = Vec::new();
                MultiGzDecoder::new(encoded.as_ref()).take(u64::from(limit) + 1).read_to_end(&mut decoded).map_err(|error| Rejection::invalid(error.to_string()))?;
                (decoded.len() <= limit as usize).ok_or_else(|| Rejection::size("Decoded observation exceeds the request limit"))?;
                Bytes::from(decoded)
            }
            false => encoded,
        };
        let batch = match format {
            Encoding::Protobuf => Batch::decode(signal, &payload).map_err(|error| Rejection::invalid(error.to_string())),
            Encoding::Json => Batch::decode_json(signal, &payload).map_err(|error| Rejection::invalid(error.to_string())),
        }?;
        Ok::<_, Rejection>((batch, slot))
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, "Could not decode OTLP observations");
        Rejection::retry("Could not decode OTLP observations")
    })??;
    let retained = receiver.history.record(&batch, arrived, None).await.map_err(|error| match error {
        HistoryError::TooLarge { .. } => Rejection::size(error.to_string()),
        error => {
            tracing::error!(%error, "Could not store OTLP observations");
            Rejection::retry("Could not store OTLP observations")
        }
    })?;
    Ok((batch.cardinality() as u64, retained.evicted))
}

struct Rejection(StatusCode, Code, String);

impl Rejection {
    fn invalid(message: String) -> Self { Self(StatusCode::BAD_REQUEST, Code::InvalidArgument, message) }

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
