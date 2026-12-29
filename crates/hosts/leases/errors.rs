use core::error::Error;
use core::time::Duration;
use std::error::Report;
use std::io;
use std::path::PathBuf;

use jiff::fmt::friendly::SpanPrinter;
use jsonrpsee_types::ErrorCode;
use tokio_util::codec::LinesCodecError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}{}", data.as_ref().map_or_default(|subject| format!(" ({subject})")))]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    pub data: Option<String>,
}

impl Refusal {
    #[must_use]
    pub fn internal(error: impl Error) -> Self { Self { code: ErrorCode::InternalError.code(), message: Report::new(error).to_string(), data: None } }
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
    #[error("the lease server neither started nor stopped within {}", SpanPrinter::new().unsigned_duration_to_string(limit))]
    Timeout { limit: Duration },
    #[error("could not start the lease server")]
    Start(#[source] io::Error),
    #[error("the lease endpoint belongs to {}, expected process {started}", actual.map_or_else(|| "an unidentified process".to_owned(), |pid| format!("process {pid}")))]
    Peer { started: u32, actual: Option<u32> },
    #[error("another lease server holds `{}`", path.display())]
    Locked { path: PathBuf },
    #[error("could not use lease endpoint `{}`", path.display())]
    Endpoint { path: PathBuf, source: io::Error },
    #[error("the lease connection failed")]
    Io(#[from] io::Error),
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
            LinesCodecError::MaxLineLengthExceeded => Self::Io(io::ErrorKind::InvalidData.into()),
        }
    }
}
