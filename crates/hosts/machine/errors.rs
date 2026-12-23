use core::fmt;
use std::io;
use std::process::ExitStatus;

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
    #[error("`{command}` could not run on `{host}`")]
    Start { host: String, command: String, source: io::Error },
    #[error("`{command}` on `{host}` exited {status}{}", detail(stderr))]
    Exited { host: String, command: String, status: u32, stderr: String },
    #[error("`{command}` on `{host}` ended with {status}{}", detail(stderr))]
    Ended { host: String, command: String, status: ExitStatus, stderr: String },
    #[error("`{host}` timed out during {operation}")]
    Timeout { host: String, operation: String },
    #[cfg(feature = "ssh")]
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl MachineError {
    #[must_use]
    #[cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, reason = "The `ssh` feature reads a connection failure here"))]
    pub fn is_retryable(&self) -> bool {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(source) => source.is_retryable(),
            _ => false,
        }
    }

    #[must_use]
    #[cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, reason = "The `ssh` feature reads a connection failure here"))]
    pub fn is_connection_lost(&self) -> bool {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(source) => source.is_transport_loss() || matches!(source, zirbana_ssh::SshError::NoExitStatus { .. }),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_existing_file(&self) -> bool {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(source) => matches!(source, zirbana_ssh::SshError::FileExists { .. }),
            Self::Io(source) => source.kind() == io::ErrorKind::AlreadyExists,
            _ => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn detail(stderr: &str) -> impl fmt::Display {
    fmt::from_fn(move |out| match stderr {
        "" => Ok(()),
        text => write!(out, ": {text}"),
    })
}
