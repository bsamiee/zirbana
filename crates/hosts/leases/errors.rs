use core::error::Error;
use core::time::Duration;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::ExitStatus;

use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::codec::LinesCodecError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}{}", data.as_ref().and_then(Value::as_str).map_or_default(|subject| format!(" ({subject})")))]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl Refusal {
    #[must_use]
    pub fn new(error: impl Error, data: &impl Serialize) -> Self {
        const SERVER_ERROR: i32 = -32000;
        serde_json::to_value(data).map_or_else(Self::internal, |data| Self { code: SERVER_ERROR, message: Report::new(error).to_string(), data: Some(data) })
    }

    #[must_use]
    pub fn internal(error: impl Error) -> Self { Self { code: ErrorCode::InternalError.code(), message: Report::new(error).to_string(), data: None } }

    #[must_use]
    pub fn data<T: DeserializeOwned>(&self) -> Option<T> { serde::Deserialize::deserialize(self.data.as_ref()?).ok() }

    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self.code.into() {
            ErrorCode::ParseError | ErrorCode::OversizedRequest | ErrorCode::InvalidRequest | ErrorCode::InvalidParams => ErrorKind::InvalidInput,
            ErrorCode::MethodNotFound => ErrorKind::Unsupported,
            ErrorCode::ServerIsBusy => ErrorKind::ResourceBusy,
            ErrorCode::InternalError | ErrorCode::ServerError(_) => ErrorKind::Other,
        }
    }
}

impl From<ErrorCode> for Refusal {
    fn from(code: ErrorCode) -> Self { Self { code: code.code(), message: code.message().to_owned(), data: None } }
}

impl From<Refusal> for ErrorObjectOwned {
    fn from(Refusal { code, message, data }: Refusal) -> Self { ErrorObject::owned(code, message, data) }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LeaseError {
    #[error("the lease connection closed")]
    Closed,
    #[error("the lease server refused")]
    Refused(#[source] Refusal),
    #[error("could not read the message of the lease peer at `{path}`")]
    Decode { path: String, source: serde_json::Error },
    #[error("could not encode the lease message")]
    Encode(#[source] serde_json::Error),
    #[error("the lease server neither started nor stopped within {limit:?}")]
    Timeout { limit: Duration },
    #[error("could not start the lease server")]
    Start(#[source] io::Error),
    #[error("the lease server ended before it was ready ({status})")]
    Exited { status: ExitStatus },
    #[error("the lease endpoint belongs to {}, expected process {started}", actual.map_or_else(|| "an unidentified process".to_owned(), |pid| format!("process {pid}")))]
    Peer { started: u32, actual: Option<u32> },
    #[error("another lease server holds `{}`", path.display())]
    Locked { path: PathBuf },
    #[error("could not use lease endpoint `{}`", path.display())]
    Endpoint { path: PathBuf, source: io::Error },
    #[error("the lease connection failed")]
    Io(#[from] io::Error),
}

impl LeaseError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Closed => ErrorKind::ConnectionAborted,
            Self::Refused(refusal) => refusal.kind(),
            Self::Decode { .. } | Self::Exited { .. } => ErrorKind::Other,
            Self::Encode(_) => ErrorKind::InvalidInput,
            Self::Timeout { .. } => ErrorKind::TimedOut,
            Self::Peer { .. } => ErrorKind::AddrInUse,
            Self::Locked { .. } => ErrorKind::ResourceBusy,
            Self::Start(source) | Self::Endpoint { source, .. } | Self::Io(source) => source.kind(),
        }
    }
}

impl From<LeaseError> for Refusal {
    fn from(error: LeaseError) -> Self {
        match error {
            LeaseError::Refused(refusal) => refusal,
            error => Self::internal(error),
        }
    }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for LeaseError {
    fn from(error: serde_path_to_error::Error<serde_json::Error>) -> Self { Self::Decode { path: error.path().to_string(), source: error.into_inner() } }
}

impl From<LinesCodecError> for LeaseError {
    fn from(error: LinesCodecError) -> Self {
        match error {
            LinesCodecError::Io(source) => Self::Io(source),
            LinesCodecError::MaxLineLengthExceeded => Self::Io(ErrorKind::InvalidData.into()),
        }
    }
}
