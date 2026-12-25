use core::time::Duration;
use std::io;
use std::path::PathBuf;

use jiff::fmt::friendly::SpanPrinter;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}{}", data.as_ref().map_or_default(|details| format!(" ({details})")))]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    pub data: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LeaseError {
    #[error("lease key {value:?} is empty or contains a control character")]
    InvalidKey { value: String },
    #[error("a timed lease cannot use a lifetime of {}", SpanPrinter::new().unsigned_duration_to_string(ttl))]
    InvalidLifetime { ttl: Duration },
    #[error("the lease stream closed before completing the exchange")]
    Closed,
    #[error("the lease peer refused the request")]
    Refused(#[source] Refusal),
    #[error("the lease peer sent {found}")]
    Protocol { found: String, source: Option<serde_json::Error> },
    #[error("the lease frame exceeded {limit} bytes")]
    Oversized { limit: usize },
    #[error("could not encode the lease message")]
    Encode(#[from] serde_json::Error),
    #[error("the shared lease behind these exclusive ones was lost")]
    LeaseLost(#[source] Box<Self>),
    #[error("the lease server did not admit this client")]
    Admission(#[source] Box<Self>),
    #[error("{operation} did not finish within {}", SpanPrinter::new().unsigned_duration_to_string(limit))]
    Timeout { operation: &'static str, limit: Duration },
    #[error("could not start the lease server")]
    Start(#[source] io::Error),
    #[error("the lease endpoint belongs to {}, expected process {started}", actual.map_or_else(|| "an unidentified process".to_owned(), |pid| format!("process {pid}")))]
    Peer { started: u32, actual: Option<u32> },
    #[error("another lease server holds `{}`", path.display())]
    Locked { path: PathBuf },
    #[error("could not use lease endpoint `{}`", path.display())]
    Endpoint { path: PathBuf, source: io::Error },
    #[error("could not identify process {pid} and its start")]
    Process { pid: u32, source: Option<sysinfo::Error> },
    #[error("the lease stream failed")]
    Io(#[from] io::Error),
}

impl LeaseError {
    pub(crate) fn protocol(found: impl Into<String>) -> Self { Self::Protocol { found: found.into(), source: None } }
}
