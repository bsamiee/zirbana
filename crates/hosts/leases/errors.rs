use core::error::Error;
use core::time::Duration;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::ExitStatus;

use jsonrpsee_types::error::CALL_EXECUTION_FAILED_CODE;
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::codec::LinesCodecError;

use crate::protocol::read;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, derive_more::Deref, derive_more::From, derive_more::Into, thiserror::Error)]
#[error("{}{}", .0.message(), .0.data().and_then(|data| read::<String>(data.get()).ok()).map_or_default(|subject| format!(" ({subject})")))]
#[from(ErrorCode, ErrorObjectOwned)]
pub struct Refusal(ErrorObjectOwned);

impl Refusal {
    pub fn new(error: impl Error, data: &impl Serialize) -> Self { Self(ErrorObject::owned(CALL_EXECUTION_FAILED_CODE, Report::new(error).to_string(), Some(data))) }

    pub fn internal(error: impl Error) -> Self { Self(ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(error).to_string(), None::<()>)) }

    pub fn data<T: DeserializeOwned>(&self) -> Option<T> { read(self.0.data()?.get()).ok() }

    pub fn kind(&self) -> ErrorKind {
        match self.0.code().into() {
            ErrorCode::ParseError | ErrorCode::OversizedRequest | ErrorCode::InvalidRequest | ErrorCode::InvalidParams => ErrorKind::InvalidInput,
            ErrorCode::MethodNotFound => ErrorKind::Unsupported,
            ErrorCode::ServerIsBusy => ErrorKind::ResourceBusy,
            ErrorCode::InternalError | ErrorCode::ServerError(_) => ErrorKind::Other,
        }
    }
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
