use std::io;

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
    Ssh(zirbana_ssh::SshError),
    #[error(transparent)]
    Io(io::Error),
}

#[cfg(feature = "ssh")]
impl From<zirbana_ssh::SshError> for MachineError {
    fn from(failure: zirbana_ssh::SshError) -> Self {
        match failure {
            zirbana_ssh::SshError::Command { host, source } => Self::Command { host, source },
            failure => Self::Ssh(failure),
        }
    }
}

impl From<io::Error> for MachineError {
    fn from(failure: io::Error) -> Self { failure.downcast().unwrap_or_else(Self::Io) }
}

impl MachineError {
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(source) => source.is_retryable(),
            Self::Malformed { .. } | Self::Failed { .. } | Self::Command { .. } | Self::Timeout { .. } | Self::Io(_) => false,
        }
    }

    #[must_use]
    pub fn is_connection_lost(&self) -> bool {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(source) => source.is_transport_loss() || matches!(source, zirbana_ssh::SshError::NoExitStatus { .. }),
            Self::Malformed { .. } | Self::Failed { .. } | Self::Command { .. } | Self::Timeout { .. } | Self::Io(_) => false,
        }
    }
}
