use core::fmt;
use core::num::NonZero;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatusError;

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use tracing_subscriber::filter::ParseError;
use zirbana_deployment::DeploymentError;
use zirbana_document::Refusal;

use crate::commands::emit::{Language, Output};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Found {
    Neither,
    Both,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub(crate) enum Operation {
    #[display("read the definition")]
    Read,
    #[display("start {}", _0.program())]
    Start(Language),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum CliError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("`ZIRBANA_LOG` holds no filter of events")]
    Log(#[from] ParseError),
    #[error(fmt = definitions)]
    Definitions { found: Found },
    #[error("definition `{}` failed", language.file())]
    Failed { language: Language, source: ExitStatusError },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: Output },
    #[error("definition `{}` wrote a map of its records' sites this engine cannot read", language.file())]
    Unmapped { language: Language, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{}", fmt::from_fn(|out| site(written, out)))]
    Shaped { source: serde_path_to_error::Error<serde_json::Error>, written: Option<(PathBuf, NonZero<u32>)> },
    #[error("{}: {}", fmt::from_fn(|out| site(written, out)), refusals.iter().format("\n"))]
    Refused { refusals: NEVec<Refusal>, written: Option<(PathBuf, NonZero<u32>)> },
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Session(#[from] zirbana_session::SessionError),
}

impl From<CliError> for ExitCode {
    fn from(value: CliError) -> Self {
        match value {
            CliError::Io { operation: _, source } | CliError::File(source) => source.into(),
            CliError::Log(_) => Self::Usage,
            CliError::Definitions { found: Found::Neither } => Self::NoInput,
            CliError::Definitions { found: Found::Both }
            | CliError::Failed { language: _, source: _ }
            | CliError::Unwritten { language: _, output: _ }
            | CliError::Unmapped { language: _, source: _ } => Self::Config,
            CliError::Shaped { source: _, written: _ } | CliError::Refused { refusals: _, written: _ } => Self::DataErr,
            CliError::Deployment(error) => error.into(),
            CliError::Session(error) => error.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn definitions(found: &Found, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    let (typescript, python) = (Language::TypeScript.file(), Language::Python.file());
    match found {
        Found::Neither => write!(out, "this directory holds no definition, `{typescript}` or `{python}`"),
        Found::Both => write!(out, "this directory holds both `{typescript}` and `{python}`, where a definition is one file"),
    }
}

#[expect(clippy::ref_option, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn site(written: &Option<(PathBuf, NonZero<u32>)>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    match written {
        Some((file, line)) => write!(out, "the definition printed a document this engine refuses, written at {}:{line}", file.display()),
        None => out.write_str("the definition printed a document this engine refuses"),
    }
}
