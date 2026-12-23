use core::fmt;
use std::io;

use nonempty_collections::NEVec;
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
    #[error("BuildKit failed to build `{name}`{}", fmt::from_fn(|out| if output.is_empty() { Ok(()) } else { write!(out, "\n{output}") }))]
    Solve { name: String, output: Box<str>, source: Box<tonic::Status> },
    #[error("the connection to BuildKit ended before `{name}` was built")]
    Connection { name: String, source: hyper::Error },
    #[error("BuildKit reported no image digest for `{name}`")]
    NoDigest { name: String },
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

impl From<SourceError> for NEVec<BuildError> {
    fn from(failure: SourceError) -> Self { Self::new(failure.into()) }
}

impl From<EcosystemError> for NEVec<BuildError> {
    fn from(failure: EcosystemError) -> Self { Self::new(failure.into()) }
}
