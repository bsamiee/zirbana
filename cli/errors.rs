use core::error::Error;
use std::path::PathBuf;
use std::{io, process};

use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_terminal::{TerminalError, program};

use crate::arguments::CompiledDefinition;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("a home directory is required through `HOME` or `--home`")]
    MissingHome,
    #[error("the requests of this command arrive on standard input. State the file of the definition in place of `--definition -`")]
    Input,
    #[error("invalid log filter in `--log` or `ZIRBANA_LOG`")]
    Log(#[from] ParseError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

impl CliError {
    pub(crate) fn during(operation: &'static str) -> impl Fn(io::Error) -> Self + Copy { move |source| DeploymentError::from(source).during(operation).into() }
}

impl From<TerminalError> for CliError {
    fn from(value: TerminalError) -> Self { Self::Deployment(value.into()) }
}

impl From<CliError> for DeploymentError {
    fn from(error: CliError) -> Self {
        match error {
            CliError::Deployment(error) => error,
            usage @ (CliError::MissingHome | CliError::Input | CliError::Log(_)) => Self::reported(FailureClass::Refused, usage.to_string()),
        }
    }
}

#[derive(Debug, derive_more::Display)]
#[display("{error}")]
pub(crate) struct CommandFailure {
    pub(crate) error: Box<CliError>,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) definition: Option<CompiledDefinition>,
}

impl Error for CommandFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.error.source() }
}

impl program::Failure for CommandFailure {
    fn exit_code(&self) -> process::ExitCode {
        const WAITING_FOR_A_PERSON: u8 = 3;
        let CliError::Deployment(error) = self.error.as_ref() else { return ExitCode::Usage.into() };
        match error.class() {
            FailureClass::Paused => WAITING_FOR_A_PERSON.into(),
            FailureClass::Refused => ExitCode::DataErr.into(),
            FailureClass::Unavailable => ExitCode::Unavailable.into(),
            FailureClass::Defect => ExitCode::Software.into(),
            FailureClass::Retry => ExitCode::TempFail.into(),
            FailureClass::Forbidden => ExitCode::NoPerm.into(),
        }
    }

    fn next_command(&self) -> Option<String> {
        let CliError::Deployment(error) = self.error.as_ref() else { return None };
        let definition = match &self.definition {
            None => String::new(),
            Some(CompiledDefinition::File(file)) => format!(" --definition={}", shlex::try_quote(&file.display().to_string()).ok()?),
            Some(CompiledDefinition::Input) => return None,
        };
        Some(format!("{} {}{definition}", env!("CARGO_BIN_NAME"), error.advice()?.in_directory(self.directory.as_deref())))
    }
}
