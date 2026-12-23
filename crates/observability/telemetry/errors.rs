use core::fmt;
use core::time::Duration;
use std::io;

use reqwest::StatusCode;
use reqwest::header::HeaderValue;
use serde::Serializer;
use thiserror::Error;
use tonic::Code;
use tonic_types::StatusExt;

#[cfg(feature = "docker")]
#[derive(Debug, Error)]
pub enum ContainerFailure {
    #[error("Docker returned no current container sample")]
    NoSample,
    #[error("Docker container sampling exceeded its deadline")]
    SampleDeadline(#[source] tokio::time::error::Elapsed),
    #[error("Docker container inspection exceeded its deadline")]
    InspectionDeadline(#[source] tokio::time::error::Elapsed),
    #[error("Docker omitted the container state")]
    NoState,
    #[error("Docker returned an invalid time")]
    Time(#[from] jiff::Error),
    #[error("Container metrics are unavailable for Docker platform {0}")]
    Platform(String),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
}

#[derive(Debug, Error)]
pub enum InvalidSetting {
    #[error("unsupported value {0}")]
    Value(String),
    #[error("parse endpoint")]
    Url(#[from] url::ParseError),
    #[error("parse timeout in milliseconds")]
    Timeout(#[from] core::num::ParseIntError),
    #[error("parse gRPC endpoint")]
    Endpoint(#[from] tonic::transport::Error),
    #[error("read certificate or client identity")]
    File(#[from] io::Error),
}

#[derive(Debug, Error)]
pub enum ExportFailure {
    #[error("invalid OTLP setting {name}")]
    Setting { name: String, source: InvalidSetting },
    #[error("encode OTLP body")]
    Encode(#[from] io::Error),
    #[error("send OTLP")]
    Transport(#[from] reqwest::Error),
    #[error("OTLP receiver returned HTTP {status}{}", message.as_deref().map_or_else(String::new, |text| format!(": {text}")))]
    Status { status: StatusCode, retry_after: Option<Duration>, message: Option<String> },
    #[error("OTLP receiver returned content type {actual:?}, expected {expected}")]
    ContentType { actual: Option<HeaderValue>, expected: &'static str },
    #[error("OTLP {direction} exceeded {limit} bytes")]
    Size { direction: &'static str, limit: usize },
    #[error("connect to OTLP")]
    Connect(#[from] tonic::transport::Error),
    #[error("OTLP receiver returned gRPC status")]
    Grpc(#[source] Box<tonic::Status>),
    #[error("OTLP export exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("decode OTLP response")]
    Response(#[from] prost::DecodeError),
    #[error("OTLP JSON")]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("OTLP receiver reported {reported} rejected records for a batch of {sent}")]
    Count { reported: i64, sent: usize },
}

impl From<tonic::Status> for ExportFailure {
    fn from(status: tonic::Status) -> Self { Self::Grpc(Box::new(status)) }
}

impl ExportFailure {
    pub(crate) fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status {
                status: StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT,
                retry_after,
                ..
            } => Some(retry_after.unwrap_or_default()),
            Self::Grpc(status) => {
                let delay = status.get_details_retry_info().map(|details| details.retry_delay.unwrap_or_default());
                match status.code() {
                    Code::ResourceExhausted => delay,
                    Code::OutOfRange if oversized_codec(status) => None,
                    Code::Cancelled | Code::DeadlineExceeded | Code::Aborted | Code::OutOfRange | Code::Unavailable | Code::DataLoss => Some(delay.unwrap_or_default()),
                    _ => None,
                }
            }
            Self::Transport(source) if source.is_connect() || source.is_request() => Some(Duration::ZERO),
            _ => None,
        }
    }
}

fn oversized_codec(status: &tonic::Status) -> bool {
    status.details().is_empty()
        && core::error::Error::source(status).is_none()
        && ["Error, decoded message length too large:", "Error, encoded message length too large:"].into_iter().any(|prefix| status.message().starts_with(prefix))
}

#[cfg(feature = "prometheus")]
#[derive(Debug, Error)]
pub enum ScrapeFailure {
    #[error("request Prometheus exposition")]
    Http(#[from] reqwest::Error),
    #[error("Prometheus endpoint returned HTTP {0}")]
    Status(StatusCode),
    #[error("Prometheus endpoint returned an unsupported content type {0:?}")]
    Media(HeaderValue),
    #[error("Prometheus exposition exceeded {0} bytes")]
    Size(u64),
    #[error("decode Prometheus exposition")]
    Parse(#[from] prometheus_scraper::ParseError),
    #[error("convert Prometheus metric {name}: {reason}")]
    Metric { name: String, reason: &'static str },
    #[error("Prometheus timestamp cannot be represented in OTLP: {seconds} seconds and {nanos} nanoseconds")]
    Timestamp { seconds: i64, nanos: i32 },
    #[error("Prometheus parsing task failed")]
    Task(#[from] tokio::task::JoinError),
    #[error("Prometheus parsing exceeded the scrape deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
}

#[cfg(feature = "history")]
#[derive(Debug, Error)]
pub enum HistoryFailure {
    #[error("open observation history `{}`", path.display())]
    Open { path: std::path::PathBuf, source: sqlx::Error },
    #[error("observation history is open for reading only")]
    ReadOnly,
    #[error("observation start {since} is later than end {until}")]
    Times { since: jiff::Timestamp, until: jiff::Timestamp },
    #[error("invalid OpenTelemetry trace ID {0}. Use 32 hexadecimal characters")]
    Trace(String),
    #[error("batch cursor {0} applies only to raw observations")]
    Cursor(i64),
    #[error("observe history")]
    Database(#[from] sqlx::Error),
    #[error("observation batch is {bytes} bytes, exceeding the retained payload limit of {limit}")]
    TooLarge { bytes: usize, limit: u64 },
    #[error("decode the stored observation timestamp")]
    Time(#[from] jiff::Error),
}

pub(crate) fn diagnostic<S: Serializer>(error: &impl fmt::Display, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(error) }
