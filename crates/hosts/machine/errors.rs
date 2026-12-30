use std::io::{self, ErrorKind};
#[cfg(feature = "ssh")]
use std::sync::Arc;

#[cfg(feature = "ssh")]
use zirbana_ssh::{NoExitStatus, SshError};
use zirbana_terminal::process::CommandError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MachineError {
    #[error("`{host}` reported a missing or malformed {subject}")]
    Malformed {
        host: String,
        subject: String,
        #[source]
        source: Option<Box<dyn core::error::Error + Send + Sync>>,
    },
    #[error("`{host}` cannot {operation}")]
    Failed {
        host: String,
        operation: String,
        #[source]
        source: Option<Box<dyn core::error::Error + Send + Sync>>,
    },
    #[error("a command on `{host}` failed")]
    Command { host: String, source: CommandError },
    #[error("`{host}` timed out during {operation}")]
    Timeout { host: String, operation: String },
    #[cfg(feature = "ssh")]
    #[error(transparent)]
    Ssh(Arc<SshError>),
    #[error(transparent)]
    Io(io::Error),
}

#[cfg(feature = "ssh")]
impl From<SshError> for MachineError {
    fn from(failure: SshError) -> Self {
        match failure {
            SshError::Command { host, source } => Self::Command { host, source },
            failure => Self::Ssh(Arc::new(failure)),
        }
    }
}

impl From<io::Error> for MachineError {
    fn from(failure: io::Error) -> Self { failure.downcast().unwrap_or_else(Self::Io) }
}

impl MachineError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Timeout { .. } => ErrorKind::TimedOut,
            #[cfg(feature = "ssh")]
            Self::Ssh(failure) => failure.kind(),
            Self::Io(failure) => failure.kind(),
            Self::Failed { source: Some(source), .. } => {
                let cause = source.downcast_ref::<io::Error>().map(io::Error::kind);
                cause.or_else(|| source.downcast_ref::<Self>().map(Self::kind)).unwrap_or(ErrorKind::Other)
            }
            Self::Command { source, .. } if source.diagnostic.lines().next_back().is_some_and(|line| line.starts_with("sudo: ")) => ErrorKind::PermissionDenied,
            Self::Failed { source: None, .. } | Self::Malformed { .. } | Self::Command { .. } => ErrorKind::Other,
        }
    }

    #[must_use]
    pub fn is_connection_lost(&self) -> bool {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(source) => source.is_transport_loss() || matches!(&**source, SshError::NoExitStatus { reason: NoExitStatus::Missing, .. }),
            Self::Malformed { .. } | Self::Failed { .. } | Self::Command { .. } | Self::Timeout { .. } | Self::Io(_) => false,
        }
    }
}
