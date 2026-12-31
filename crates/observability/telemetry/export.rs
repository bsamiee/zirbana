use core::{error::Error, fmt, num::NonZero, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use reqwest::header::HeaderMap;
use reqwest::{StatusCode, Url};
use tonic::Code;

use self::configuration::Settings;
use self::requests::Route;
#[cfg(feature = "storage")]
use crate::storage::StoreError;
use crate::{Acceptance, Payload, Protocol, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod configuration;
mod requests;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DESTINATIONS]

#[derive(Debug, Clone, Default)]
pub struct Destinations {
    pub base: Option<Destination>,
    pub signals: BTreeMap<Signal, Destination>,
    pub headers: HeaderMap,
    pub timeout: Duration = Duration::from_secs(10),
    pub request_bytes: NonZero<usize> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub response_bytes: NonZero<usize> = const { NonZero::new(4 * 1024 * 1024).unwrap() },
    pub identify_batches: bool = false,
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub endpoint: Url,
    pub protocol: Option<Protocol>,
}

impl From<Destination> for Destinations {
    fn from(base: Destination) -> Self { Self { base: Some(base), ..Self::default() } }
}

// --- [EXPORTERS]

#[derive(Clone)]
pub struct OtlpExporter(Arc<[Route; 3]>);

impl fmt::Debug for OtlpExporter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("OtlpExporter").finish_non_exhaustive() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    Refused,
    Retryable { after: Duration },
    Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum Answer {
    #[strum(to_string = "HTTP {0}")]
    Http(StatusCode),
    #[strum(to_string = "gRPC {0}")]
    Grpc(Code),
}

impl Answer {
    fn disposition(self, advice: Option<Duration>) -> Disposition {
        match (self, advice) {
            (
                Self::Http(StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT)
                | Self::Grpc(Code::Cancelled | Code::DeadlineExceeded | Code::Aborted | Code::OutOfRange | Code::Unavailable | Code::DataLoss),
                after,
            ) => Disposition::Retryable { after: after.unwrap_or_default() },
            (Self::Grpc(Code::ResourceExhausted), Some(after)) => Disposition::Retryable { after },
            (Self::Http(_) | Self::Grpc(_), _) => Disposition::Refused,
        }
    }

    fn kind(self) -> ErrorKind {
        match self {
            Self::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) | Self::Grpc(Code::Unauthenticated | Code::PermissionDenied) => ErrorKind::PermissionDenied,
            Self::Http(StatusCode::REQUEST_TIMEOUT) | Self::Grpc(Code::DeadlineExceeded) => ErrorKind::TimedOut,
            Self::Http(StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS) | Self::Grpc(Code::Aborted | Code::ResourceExhausted) => ErrorKind::ResourceBusy,
            Self::Grpc(Code::FailedPrecondition | Code::InvalidArgument | Code::NotFound | Code::OutOfRange | Code::Unimplemented) => ErrorKind::InvalidInput,
            Self::Http(status) if status.is_client_error() => ErrorKind::InvalidInput,
            Self::Http(_) | Self::Grpc(_) => ErrorKind::Other,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeliveryError {
    #[error("invalid OTLP setting {name}")]
    Setting { name: String, source: Box<dyn Error + Send + Sync> },
    #[error("encode OTLP body")]
    Encode(#[from] io::Error),
    #[error("send OTLP")]
    Transport(#[from] reqwest::Error),
    #[error("OTLP receiver returned {answer}{}", message.as_deref().map_or_else(String::new, |text| format!(": {text}")))]
    Answered { answer: Answer, disposition: Disposition, message: Option<String> },
    #[error("OTLP request exceeded {limit} bytes")]
    RequestSize { limit: usize },
    #[error("OTLP response exceeded {limit} bytes")]
    ResponseSize { limit: usize },
    #[error("OTLP export exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("OTLP receiver answered outside the protocol: {0}")]
    Response(String),
    #[cfg(feature = "storage")]
    #[error("read or settle a delivery")]
    Store(#[from] StoreError),
}

impl DeliveryError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Setting { .. } | Self::RequestSize { .. } => ErrorKind::InvalidInput,
            Self::Encode(source) => source.kind(),
            Self::Transport(source) if source.is_builder() => ErrorKind::InvalidInput,
            Self::Transport(source) if source.is_timeout() => ErrorKind::TimedOut,
            Self::Deadline(_) => ErrorKind::TimedOut,
            Self::Answered { answer, .. } => answer.kind(),
            #[cfg(feature = "storage")]
            Self::Store(source) => source.kind(),
            Self::Transport(_) | Self::Response(_) | Self::ResponseSize { .. } => ErrorKind::Other,
        }
    }

    pub fn disposition(&self) -> Disposition {
        match self {
            Self::RequestSize { .. } | Self::ResponseSize { .. } | Self::Encode(_) => Disposition::Refused,
            Self::Transport(source) if !source.is_builder() => Disposition::Retryable { after: Duration::ZERO },
            Self::Setting { .. } | Self::Transport(_) | Self::Deadline(_) | Self::Response(_) => Disposition::Waiting,
            #[cfg(feature = "storage")]
            Self::Store(_) => Disposition::Waiting,
            Self::Answered { disposition, .. } => *disposition,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpExporter {
    pub fn new(destinations: &Destinations, environment: impl IntoIterator<Item = (OsString, OsString)>) -> Result<Self, DeliveryError> {
        let settings = Settings::new(destinations, environment);
        let mut clients = HashMap::new();
        let mut route = |signal| Route::new(signal, destinations, &settings, &mut clients);
        Ok(Self(Arc::new([route(Signal::Metrics)?, route(Signal::Logs)?, route(Signal::Traces)?])))
    }

    pub async fn send(&self, payload: &Payload) -> Result<Acceptance, DeliveryError> { self.route(payload.signal).deliver(payload).await }

    #[cfg(feature = "serve")]
    pub(crate) fn endpoints(&self) -> impl Iterator<Item = &Url> { self.0.iter().map(|route| &route.endpoint) }

    #[cfg(feature = "storage")]
    pub(crate) fn identifies_batches(&self) -> bool { self.0.iter().all(|route| route.identify_batches) }

    #[cfg(feature = "storage")]
    pub(crate) fn timeout(&self, signal: Signal) -> Duration { self.route(signal).timeout }

    fn route(&self, signal: Signal) -> &Route {
        let [metrics, logs, traces] = &*self.0;
        match signal {
            Signal::Metrics => metrics,
            Signal::Logs => logs,
            Signal::Traces => traces,
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::configuration::VARIABLE_PREFIX;
