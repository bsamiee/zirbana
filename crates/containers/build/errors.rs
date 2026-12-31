use core::fmt;
use core::time::Duration;
use std::error::Report;
use std::io::{self, ErrorKind};

use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use zirbana_docker::DockerError;
use zirbana_registry::{RegistryError, platforms};

use crate::ecosystems::EcosystemError;
use crate::source::SourceError;
use crate::variables::VariableError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    #[error("{}", _0.iter().map(Report::new).format("\n"))]
    Independent(NEVec<Self>),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error(transparent)]
    Variable(#[from] VariableError),
    #[error("the build of `{name}` exited with status {code} at {step}{}", printed(output))]
    Command { name: String, step: String, code: u32, output: Box<str> },
    #[error("BuildKit cannot build `{name}`{}{}: {reason}", stated(" at", step.as_ref()), stated(", line", line.as_ref()))]
    Dockerfile { name: String, step: Option<String>, line: Option<usize>, image: Option<Box<Reference>>, reason: Box<str> },
    #[error("BuildKit failed to build `{name}`{}: {reason}{}", stated(" at", step.as_ref()), printed(output))]
    Solve { name: String, step: Option<String>, reason: Box<str>, output: Box<str> },
    #[error("the builder of `{name}` has no disk space, memory or open files left: {reason}")]
    Exhausted { name: String, reason: Box<str> },
    #[error("the connection to BuildKit failed: {reason}")]
    Connection { reason: Box<str> },
    #[error("the project's own tool in `{image}` did not finish reading it within {within:?}")]
    Unread { image: String, within: Duration },
    #[error("no builder runs {}, and no build of it exists", platforms::display(platform))]
    Unoffered { platform: Box<Platform> },
    #[error("only a builder can say what `{input}` is at the moment, and none answers")]
    Unresolved { input: String },
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl BuildError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Independent(failures) => failures.iter().map(Self::kind).find(|kind| *kind == ErrorKind::InvalidInput).unwrap_or_else(|| failures.first().kind()),
            Self::Source(SourceError::Io(source)) | Self::Io(source) => source.kind(),
            Self::Registry(source) => source.kind(),
            Self::Docker(source) => source.kind(),
            Self::Source(_) | Self::Ecosystem(_) | Self::Variable(_) | Self::Command { .. } | Self::Dockerfile { .. } | Self::Unoffered { .. } => ErrorKind::InvalidInput,
            Self::Exhausted { .. } => ErrorKind::StorageFull,
            Self::Connection { .. } | Self::Unresolved { .. } => ErrorKind::NotConnected,
            Self::Solve { .. } => ErrorKind::Other,
            Self::Unread { .. } => ErrorKind::TimedOut,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn stated(before: &str, value: Option<&impl fmt::Display>) -> impl fmt::Display { fmt::from_fn(move |out| value.into_iter().try_for_each(|value| write!(out, "{before} {value}"))) }

fn printed(output: &str) -> impl fmt::Display {
    fmt::from_fn(move |out| match output {
        "" => Ok(()),
        output => write!(out, "\n{output}"),
    })
}
