use core::error::Error;
use std::io;
use std::path::{Path, PathBuf};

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

#[derive(Debug, derive_more::Display)]
#[display("{error}")]
pub(crate) struct Failed {
    pub(crate) error: Box<CliError>,
    pub(crate) directory: Option<PathBuf>,
}

impl Error for Failed {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.error.source() }
}

impl program::Failure for Failed {
    fn exit_code(&self) -> ExitCode {
        match self.error.as_ref() {
            CliError::MissingHome | CliError::Log(_) => ExitCode::Usage,
            CliError::Transport(TransportError::Serve(source)) if source.is_panic() => status(FailureClass::Defect),
            CliError::Transport(_) => status(FailureClass::Unavailable),
            CliError::Worker(ServeError::Connection { source }) => status(source.into()),
            CliError::Worker(ServeError::Protocol { .. }) => status(FailureClass::Refused),
            CliError::Worker(ServeError::Worker(failure)) => status(failure.into()),
            CliError::Deployment(error) => status(error.class()),
        }
    }

    fn next_command(&self) -> Option<String> {
        let CliError::Deployment(error) = self.error.as_ref() else { return None };
        let (recovery, environment) = error.recovery()?;
        let environment = environment.or((recovery != Recovery::Replan).then_some("<environment>"));
        let settled = if let Recovery::SettleRequest(request) = recovery { Some(format!("{request} <--id OBJECT|--absent>")) } else { None };
        let selected = self.directory.as_deref().and_then(Path::to_str).and_then(|folder| Some(format!("-C {}", shlex::try_quote(folder).ok()?)));
        let words = [Some(env!("CARGO_BIN_NAME")), selected.as_deref(), Some(recovery.request()), environment, settled.as_deref()];
        Some(words.into_iter().flatten().collect::<Vec<_>>().join(" "))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn status(class: FailureClass) -> ExitCode {
    match class {
        FailureClass::Refused => ExitCode::DataErr,
        FailureClass::Unavailable => ExitCode::Unavailable,
        FailureClass::Defect => ExitCode::Software,
        FailureClass::Retry => ExitCode::TempFail,
        FailureClass::Forbidden => ExitCode::NoPerm,
    }
}
