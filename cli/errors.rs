use core::error::Error;
use std::{io, path::PathBuf};

use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_jobs::bindings::ServeError;
use zirbana_mcp::TransportError;
use zirbana_terminal::{TerminalError, program};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("a home directory is required through `HOME` or `--home`")]
    MissingHome,
    #[error("invalid log filter in `--log` or `ZIRBANA_LOG`")]
    Log(#[from] ParseError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Worker(#[from] ServeError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

impl CliError {
    pub(crate) fn during(operation: &'static str) -> impl Fn(io::Error) -> Self + Copy { move |source| DeploymentError::from(source).during(operation).into() }

    pub(crate) fn class(&self) -> Option<FailureClass> {
        match self {
            Self::MissingHome | Self::Log(_) => None,
            Self::Transport(TransportError::Serve(source)) if source.is_panic() => Some(FailureClass::Defect),
            Self::Transport(_) => Some(FailureClass::Unavailable),
            Self::Worker(ServeError::Connection { source }) => Some(source.into()),
            Self::Worker(ServeError::Protocol { .. }) => Some(FailureClass::Refused),
            Self::Worker(ServeError::Worker(failure)) => Some(failure.into()),
            Self::Deployment(error) => Some(error.class()),
        }
    }
}

impl From<TerminalError> for CliError {
    fn from(value: TerminalError) -> Self { Self::Deployment(value.into()) }
}

#[derive(Debug, derive_more::Display)]
#[display("{error}")]
pub(crate) struct CommandFailure {
    pub(crate) error: Box<CliError>,
    pub(crate) directory: Option<PathBuf>,
}

impl Error for CommandFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.error.source() }
}

impl program::Failure for CommandFailure {
    fn exit_code(&self) -> ExitCode {
        match self.error.class() {
            None => ExitCode::Usage,
            Some(FailureClass::Refused) => ExitCode::DataErr,
            Some(FailureClass::Unavailable) => ExitCode::Unavailable,
            Some(FailureClass::Defect) => ExitCode::Software,
            Some(FailureClass::Retry) => ExitCode::TempFail,
            Some(FailureClass::Forbidden) => ExitCode::NoPerm,
        }
    }

    fn next_command(&self) -> Option<String> {
        let CliError::Deployment(error) = self.error.as_ref() else { return None };
        let selected = match &self.directory {
            Some(folder) => format!("--directory={} ", shlex::try_quote(folder.to_str()?).ok()?),
            None => String::new(),
        };
        Some(format!("{} {selected}{}", env!("CARGO_BIN_NAME"), error.advice()?))
    }
}
