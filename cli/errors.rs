use core::error::Error;
use std::borrow::Cow;
use std::path::PathBuf;
use std::process;

use sysexits::ExitCode;
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_terminal::program;

use crate::arguments::CompiledDefinition;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub(crate) enum CommandFailure {
    #[display("{_0}")]
    Usage(Cow<'static, str>),
    #[display("{error}")]
    Deployment { error: Box<DeploymentError>, directory: Option<PathBuf>, definition: Option<CompiledDefinition> },
}

impl Error for CommandFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> { if let Self::Deployment { error, .. } = self { error.source() } else { None } }
}

impl program::Failure for CommandFailure {
    fn exit_code(&self) -> process::ExitCode {
        const WAITING_FOR_A_PERSON: u8 = 3;
        let Self::Deployment { error, .. } = self else { return ExitCode::Usage.into() };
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
        let Self::Deployment { error, directory, definition } = self else { return None };
        let definition = match definition {
            None => String::new(),
            Some(CompiledDefinition::File(file)) => format!(" --definition={}", shlex::try_quote(&file.display().to_string()).ok()?),
            Some(CompiledDefinition::Input) => return None,
        };
        Some(format!("{} {}{definition}", env!("CARGO_BIN_NAME"), error.advice()?.in_directory(directory.as_deref())))
    }
}
