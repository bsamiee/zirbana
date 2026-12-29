use core::error::Error;
use core::fmt;
use core::str::Utf8Error;
use core::time::Duration;
use std::error::Report;
use std::io;

use nonempty_collections::NEVec;
use tonic::Status;
use zirbana_docker::DockerError;
use zirbana_registry::RegistryError;

use crate::ecosystems::{EcosystemError, VariableName};
use crate::source::SourceError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error(
        "BuildKit failed to build `{name}`{}: {}{}",
        fmt::from_fn(|out| step.iter().try_for_each(|step| write!(out, " at {step}"))),
        reason(status),
        printed(output)
    )]
    Solve { name: String, step: Option<String>, output: Box<str>, status: Box<Status> },
    #[error("the build of `{name}` exited with status {code} at {step}{}", printed(output))]
    Command { name: String, step: String, code: i32, output: Box<str> },
    #[error("the project's own tool in `{image}` did not finish reading it within {within:?}")]
    Unread { image: String, within: Duration },
    #[error("could not connect to BuildKit: {}", reason(_0))]
    Connection(Box<Status>),
    #[error("no builder runs {platform}, and no build of it exists")]
    Unoffered { platform: String },
    #[error("the build needs the secret `{name}`, which is not set")]
    Secret { name: VariableName },
    #[error("a generated step reads the secret `{name}` as a variable, and its value is not text")]
    SecretEncoding { name: VariableName, source: Utf8Error },
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<BuildError> for NEVec<BuildError> {
    fn from(failure: BuildError) -> Self { Self::new(failure) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn printed(output: &str) -> impl fmt::Display { fmt::from_fn(move |out| if output.is_empty() { Ok(()) } else { write!(out, "\n{output}") }) }

fn reason(status: &Status) -> impl fmt::Display {
    fmt::from_fn(|out| match (status.source(), status.message()) {
        (Some(cause), _) => write!(out, "{}", Report::new(cause)),
        (None, "") => write!(out, "{}", status.code()),
        (None, message) => out.write_str(message),
    })
}
