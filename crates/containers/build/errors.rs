use core::error::Error;
use core::fmt;
use std::error::Report;
use std::io;

use nonempty_collections::NEVec;
use tonic::Status;
use zirbana_docker::DockerError;
use zirbana_registry::RegistryError;

use crate::ecosystems::EcosystemError;
use crate::source::SourceError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Ecosystem(#[from] EcosystemError),
    #[error("BuildKit failed to build `{name}`{}: {}{}{output}", fmt::from_fn(|out| step.iter().try_for_each(|step| write!(out, " at {step}"))), reason(status), if output.is_empty() { "" } else { "\n" })]
    Solve { name: String, step: Option<String>, output: Box<str>, status: Box<Status> },
    #[error("could not connect to BuildKit")]
    Connection(#[from] hyper::Error),
    #[error("BuildKit did not list its workers")]
    Workers(#[source] Box<Status>),
    #[error("BuildKit reported no image digest for `{name}`")]
    NoDigest { name: String },
    #[error("no builder runs {platform}, and no build of it exists")]
    Unoffered { platform: String },
    #[error("`{image}` has no capture of its build")]
    Uncaptured { image: String },
    #[error("the build reads the secret `{name}`, which its caller does not supply")]
    Secret { name: String },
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

fn reason(status: &Status) -> impl fmt::Display {
    fmt::from_fn(|out| match (status.source(), status.message()) {
        (Some(cause), _) => write!(out, "{}", Report::new(cause)),
        (None, "") => write!(out, "{}", status.code()),
        (None, message) => out.write_str(message),
    })
}
