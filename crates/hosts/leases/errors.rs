use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    pub data: Option<String>,
}

impl fmt::Display for Refusal {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { code, message, data } = self;
        match data {
            Some(details) => write!(output, "{code}: {message} ({details})"),
            None => write!(output, "{code}: {message}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LeaseError {
    #[error("lease key {value:?} is empty or contains a control character")]
    InvalidKey { value: String },
    #[error("a timed lease cannot use a lifetime of {ttl:?}")]
    InvalidLifetime { ttl: Duration },
    #[error("the lease stream closed before completing the exchange")]
    Closed,
    #[error("the lease peer refused the request")]
    Refused(#[source] Refusal),
    #[error("the lease peer sent {found}")]
    Protocol { found: String, source: Option<serde_json::Error> },
    #[error("the lease frame exceeded {limit} bytes")]
    Oversized { limit: NonZero<usize> },
    #[error("could not encode the lease message")]
    Encode(#[from] serde_json::Error),
    #[error("the shared lease behind these exclusive ones was lost")]
    LeaseLost(#[source] Box<Self>),
    #[error("the server refused the first hold")]
    Admission(#[source] Box<Self>),
    #[error("{operation} did not finish within {limit:?}")]
    Timeout { operation: &'static str, limit: Duration },
    #[error("the lease endpoint belongs to process {actual:?}, expected {started}")]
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
