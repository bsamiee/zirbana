use core::iter;
use std::io;

use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_deployment::{DeploymentError, FailureClass, Recovery};
use zirbana_jobs::bindings::ServeError;
use zirbana_mcp::TransportError;
use zirbana_terminal::{TerminalError, program};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("a home directory is required through `HOME` or `--home`")]
    MissingHome,
    #[error("`ZIRBANA_LOG` holds no filter of events")]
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
}

impl From<TerminalError> for CliError {
    fn from(value: TerminalError) -> Self { Self::Deployment(value.into()) }
}

impl program::Failure for CliError {
    fn exit_code(&self) -> ExitCode {
        let class = match self {
            Self::MissingHome | Self::Log(_) => return ExitCode::Usage,
            Self::Worker(ServeError::Connection { source }) => source.into(),
            Self::Transport(TransportError::Serve(source)) if source.is_panic() => FailureClass::Defect,
            Self::Transport(_) => FailureClass::Unavailable,
            Self::Worker(ServeError::Protocol { .. }) => FailureClass::Refused,
            Self::Worker(ServeError::Worker(failure)) => failure.into(),
            Self::Deployment(error) => error.class(),
        };
        match class {
            FailureClass::Refused => ExitCode::DataErr,
            FailureClass::Unavailable => ExitCode::Unavailable,
            FailureClass::Defect => ExitCode::Software,
            FailureClass::Retry => ExitCode::TempFail,
            FailureClass::Forbidden => ExitCode::NoPerm,
        }
    }

    fn next_command(&self) -> Option<String> {
        let Self::Deployment(error) = self else { return None };
        let (recovery, environment) = error.recovery()?;
        let environment = environment.or((recovery != Recovery::Replan).then_some("<environment>"));
        let settled = if let Recovery::SettleRequest(request) = recovery { Some(format!("{request} <--id OBJECT|--absent>")) } else { None };
        Some(iter::chain([env!("CARGO_BIN_NAME"), recovery.request()], iter::chain(environment, settled.as_deref())).collect::<Vec<_>>().join(" "))
    }
}
