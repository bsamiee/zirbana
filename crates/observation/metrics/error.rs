use core::fmt;
use std::env::VarError;

use reqwest::StatusCode;
use reqwest::header::HeaderValue;
use serde::Serializer;
use thiserror::Error;

#[cfg(feature = "docker")]
#[derive(Debug, Error)]
pub enum MetricsError {
    #[error("Docker returned no current container sample")]
    NoSample,
    #[error("Docker omitted the container state")]
    NoState,
    #[error("Docker returned invalid sample time: {0}")]
    Time(#[from] jiff::Error),
    #[error("Container metrics are unavailable for Docker platform {0}")]
    Platform(String),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
}

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("unsupported OTLP protocol {0}")]
    Protocol(String),
    #[error("OTLP endpoint must use HTTP or HTTPS with a host")]
    Endpoint,
    #[error("read OTLP endpoint: {0}")]
    Url(#[from] url::ParseError),
    #[error("invalid OTLP environment variable {name}")]
    Environment { name: String, source: VarError },
    #[error("read OTLP timeout in milliseconds: {0}")]
    Timeout(#[from] core::num::ParseIntError),
    #[error("invalid OTLP headers")]
    Headers,
    #[error("send OTLP: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("OTLP receiver returned HTTP {status}")]
    Status { status: StatusCode, retry_after: Option<HeaderValue> },
    #[error("OTLP receiver returned content type {actual:?}, expected {expected}")]
    ContentType { actual: Option<HeaderValue>, expected: &'static str },
    #[error("OTLP {direction} exceeded {limit} bytes")]
    Size { direction: &'static str, limit: usize },
    #[error("connect to OTLP: {0}")]
    Connect(#[from] tonic::transport::Error),
    #[error("OTLP receiver returned gRPC status: {0}")]
    Grpc(#[source] Box<tonic::Status>),
    #[error("OTLP export exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("decode OTLP response: {0}")]
    Response(#[from] prost::DecodeError),
    #[error("OTLP JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("OTLP receiver reported {reported} rejected records for a batch of {sent}")]
    Count { reported: i64, sent: usize },
}

#[cfg(feature = "history")]
#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("observation start {since} is later than end {until}")]
    Times { since: jiff::Timestamp, until: jiff::Timestamp },
    #[error("invalid OpenTelemetry trace ID {0}. Use 32 hexadecimal characters")]
    Trace(String),
    #[error("observe history: {0}")]
    Database(#[from] sqlx::Error),
    #[error("observation batch is {bytes} bytes, exceeding the retained payload limit of {limit}")]
    TooLarge { bytes: usize, limit: u64 },
    #[error("decode the stored observation timestamp: {0}")]
    Time(#[from] jiff::Error),
    #[error("stored observation timestamp has an invalid width")]
    TimeWidth(#[from] core::array::TryFromSliceError),
    #[error("decode the stored signal kind: {0}")]
    Signal(#[from] strum::ParseError),
    #[error("decode the stored observation payload: {0}")]
    Body(#[from] prost::DecodeError),
}

pub(crate) fn diagnostic<S: Serializer>(error: &impl fmt::Display, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(error) }
