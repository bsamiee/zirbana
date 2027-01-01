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

#[derive(Debug, Clone)]
pub struct Destination {
    pub endpoint: Url,
    pub protocol: Option<Protocol>,
}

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

impl Destinations {
    pub fn of_store(endpoint: Url) -> Self { Self { identify_batches: true, ..Destination { endpoint, protocol: None }.into() } }
}

impl From<Destination> for Destinations {
    fn from(base: Destination) -> Self { Self { base: Some(base), ..Self::default() } }
}

#[derive(Clone)]
pub struct OtlpExporter(Arc<[Route; 3]>);

impl OtlpExporter {
    pub fn new(destinations: &Destinations, environment: impl IntoIterator<Item = (OsString, OsString)>) -> Result<Self, DeliveryError> {
        let settings = Settings::new(destinations, environment);
        let mut clients = HashMap::new();
        let mut route = |signal| Route::new(signal, destinations, &settings, &mut clients);
        Ok(Self(Arc::new([route(Signal::Metrics)?, route(Signal::Logs)?, route(Signal::Traces)?])))
    }

    pub async fn send(&self, payload: impl Into<Payload>) -> Result<Acceptance, DeliveryError> {
        let payload = payload.into();
        self.route(payload.signal).deliver(payload).await
    }

    pub(crate) fn route(&self, signal: Signal) -> &Route {
        let [metrics, logs, traces] = &*self.0;
        match signal {
            Signal::Metrics => metrics,
            Signal::Logs => logs,
            Signal::Traces => traces,
        }
    }
}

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
        let (_, is_repeatable) = self.failure();
        let after = advice.filter(|_| is_repeatable || self == Self::Grpc(Code::ResourceExhausted)).or(is_repeatable.then_some(Duration::ZERO));
        after.map_or(Disposition::Refused, |after| Disposition::Retryable { after })
    }

    fn failure(self) -> (ErrorKind, bool) {
        match self {
            Self::Http(StatusCode::REQUEST_TIMEOUT) | Self::Grpc(Code::DeadlineExceeded) => (ErrorKind::TimedOut, true),
            Self::Http(StatusCode::TOO_MANY_REQUESTS) | Self::Grpc(Code::Aborted) => (ErrorKind::ResourceBusy, true),
            Self::Http(StatusCode::CONFLICT) | Self::Grpc(Code::ResourceExhausted) => (ErrorKind::ResourceBusy, false),
            Self::Http(StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT) | Self::Grpc(Code::Cancelled | Code::Unavailable | Code::DataLoss) =>
                (ErrorKind::Other, true),
            Self::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) | Self::Grpc(Code::Unauthenticated | Code::PermissionDenied) => (ErrorKind::PermissionDenied, false),
            Self::Grpc(Code::OutOfRange) => (ErrorKind::InvalidInput, true),
            Self::Grpc(Code::FailedPrecondition | Code::InvalidArgument | Code::NotFound | Code::Unimplemented) => (ErrorKind::InvalidInput, false),
            Self::Http(status) if status.is_client_error() => (ErrorKind::InvalidInput, false),
            Self::Http(_) | Self::Grpc(_) => (ErrorKind::Other, false),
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
    pub fn kind(&self) -> ErrorKind { self.failure().0 }
    pub fn disposition(&self) -> Disposition { self.failure().1 }

    fn failure(&self) -> (ErrorKind, Disposition) {
        match self {
            Self::Setting { .. } => (ErrorKind::InvalidInput, Disposition::Waiting),
            Self::RequestSize { .. } => (ErrorKind::InvalidInput, Disposition::Refused),
            Self::ResponseSize { .. } => (ErrorKind::Other, Disposition::Refused),
            Self::Encode(source) => (source.kind(), Disposition::Refused),
            Self::Transport(source) if source.is_builder() => (ErrorKind::InvalidInput, Disposition::Waiting),
            Self::Transport(source) => (if source.is_timeout() { ErrorKind::TimedOut } else { ErrorKind::Other }, Disposition::Retryable { after: Duration::ZERO }),
            Self::Deadline(_) => (ErrorKind::TimedOut, Disposition::Waiting),
            Self::Response(_) => (ErrorKind::Other, Disposition::Waiting),
            Self::Answered { answer, disposition, .. } => (answer.failure().0, *disposition),
            #[cfg(feature = "storage")]
            Self::Store(source) => (source.kind(), Disposition::Waiting),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::configuration::VARIABLE_PREFIX;
