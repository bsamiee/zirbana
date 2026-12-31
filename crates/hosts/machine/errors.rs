use core::error::Error;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use zirbana_terminal::process::CommandError;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait ConnectionError: Error + Send + Sync {
    fn kind(&self) -> ErrorKind;

    fn is_login_refused(&self) -> bool;

    fn is_channel_refused(&self) -> bool;

    fn is_retryable(&self) -> bool;
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MachineError {
    #[error("`{host}` reported a missing or malformed {subject}")]
    Malformed {
        host: String,
        subject: String,
        #[source]
        source: Option<Box<dyn Error + Send + Sync>>,
    },
    #[error("`{host}` cannot {operation}")]
    Failed {
        host: String,
        operation: String,
        #[source]
        source: Option<Box<dyn Error + Send + Sync>>,
    },
    #[error("a command on `{host}` failed")]
    Command { host: String, source: CommandError },
    #[error("`{host}` timed out during {operation}")]
    Timeout { host: String, operation: String },
    #[error(transparent)]
    Connection(Arc<dyn ConnectionError>),
    #[error(transparent)]
    Io(io::Error),
}

impl From<io::Error> for MachineError {
    fn from(failure: io::Error) -> Self { failure.downcast().unwrap_or_else(Self::Io) }
}

impl From<MachineError> for io::Error {
    fn from(failure: MachineError) -> Self { Self::new(failure.kind(), failure) }
}

impl MachineError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Timeout { .. } => ErrorKind::TimedOut,
            Self::Connection(failure) => failure.kind(),
            Self::Io(failure) => failure.kind(),
            Self::Failed { source: Some(source), .. } => {
                let cause = source.downcast_ref::<io::Error>().map(io::Error::kind);
                cause.or_else(|| source.downcast_ref::<Self>().map(Self::kind)).unwrap_or(ErrorKind::Other)
            }
            Self::Command { source, .. } if source.diagnostic.lines().next_back().is_some_and(|line| line.starts_with("sudo: ")) => ErrorKind::PermissionDenied,
            Self::Failed { source: None, .. } | Self::Malformed { .. } | Self::Command { .. } => ErrorKind::Other,
        }
    }

    pub fn is_connection_lost(&self) -> bool { matches!(self, Self::Connection(failure) if failure.kind() == ErrorKind::ConnectionAborted) }
}
