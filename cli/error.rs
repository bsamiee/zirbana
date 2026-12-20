use core::{fmt, num::NonZero};
use std::{error::Report, io, path::PathBuf, process::ExitStatusError};

use itertools::Itertools;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_deployment::error::DeploymentError;

use crate::definition::{Diagnostic, Language, Output};
use zirbana_state::error::StateError;

use crate::delivery;

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Found {
    #[display("this directory holds no definition, `{}` or `{}`", Language::TypeScript.file(), Language::Python.file())]
    Neither,
    #[display("this directory holds both `{}` and `{}`, where a definition is one file", Language::TypeScript.file(), Language::Python.file())]
    Both,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub(crate) enum Operation {
    #[display("start a runtime")]
    Runtime,
    #[display("read the definition")]
    Read,
    #[display("print the document")]
    PrintDocument,
    #[display("print the report")]
    Report,
    #[display("start {}", _0.program())]
    Start(Language),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    #[error("{found}")]
    Definitions { found: Found },
    #[error("definition `{}` failed", language.file())]
    Failed { language: Language, source: ExitStatusError },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: Output },
    #[error("definition `{}` wrote a map of its records' sites this engine cannot read", language.file())]
    Unmapped { language: Language, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", fmt::from_fn(|out| site(written.as_ref(), out)))]
    Shaped { source: serde_path_to_error::Error<serde_json::Error>, written: Option<(PathBuf, NonZero<u32>)> },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Diagnostic>),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Session(#[from] zirbana_deployment::session::SessionError),
    #[error("could not open the MCP transport")]
    McpInitialize(#[from] rmcp::service::ServerInitializeError),
    #[error("the MCP transport task ended")]
    McpServe(#[from] tokio::task::JoinError),
    #[error("the MCP transport stopped unexpectedly: {0:?}")]
    McpStopped(rmcp::service::QuitReason),
    #[error(transparent)]
    Delivery(#[from] delivery::Error),
    #[error(transparent)]
    Observation(#[from] zirbana_deployment::observation::Error),
    #[error("some {0} remain unresolved")]
    Partial(&'static str),
    #[error("the user operation requires a home directory through `HOME` or `--home`")]
    MissingHome,
    #[error("{}", _0.iter().format_with("\n", |error, line| line(&Report::new(error))))]
    Multiple(Box<NEVec<Self>>),
    #[error(transparent)]
    Supervisor(#[from] zirbana_supervisor::error::SupervisorError),
}

impl From<CliError> for ExitCode {
    fn from(value: CliError) -> Self {
        match value {
            CliError::Io { operation: Operation::Start(_), .. }
            | CliError::McpInitialize(_) | CliError::McpServe(_) | CliError::McpStopped(_)
            | CliError::Partial(_) => Self::Unavailable,
            CliError::Io { operation: Operation::Runtime | Operation::Read | Operation::PrintDocument | Operation::Report, source } | CliError::File(source) => source.into(),
            CliError::Log(_) | CliError::MissingHome => Self::Usage,
            CliError::Definitions { found: Found::Neither } => Self::NoInput,
            CliError::Definitions { found: Found::Both } | CliError::Failed { .. } | CliError::Unwritten { .. } | CliError::Unmapped { .. } => Self::Config,
            CliError::Shaped { .. } | CliError::Refused(_) => Self::DataErr,
            CliError::Deployment(error) => error.into(),
            CliError::Session(error) => error.into(),
            CliError::Multiple(errors) => errors.into_iter().next().map_or(Self::Unavailable, Self::from),
            CliError::Delivery(error) => Self::from(&error),
            CliError::Observation(error) => error.exit_code(),
            CliError::Supervisor(error) => Self::from(&error),
        }
    }
}

impl CliError {
    pub(crate) fn multiple(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> {
        match NEVec::try_from_vec(errors.into_iter().collect()) {
            Ok(errors) => Err(Self::Multiple(Box::new(errors))),
            Err(_) => Ok(()),
        }
    }

    pub(crate) fn recovery(&self) -> Option<impl fmt::Display + '_> {
        match self {
            Self::Deployment(DeploymentError::Store(StateError::Held { unit, .. })) => Some(fmt::from_fn(move |out| write!(out, "{} unlock {unit}", env!("CARGO_BIN_NAME")))),
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn site(written: Option<&(PathBuf, NonZero<u32>)>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match written {
        Some((file, line)) => write!(out, "the definition printed a document this engine refuses, written at {}:{line}", file.display()),
        None => out.write_str("the definition printed a document this engine refuses"),
    }
}
