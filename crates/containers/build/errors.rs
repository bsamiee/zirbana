use core::fmt;
use std::io;

use itertools::Itertools;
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
    #[error("BuildKit failed to build `{name}`{}{}", step.as_ref().map_or_default(|step| format!(" at {step}")), fmt::from_fn(|out| if output.is_empty() { Ok(()) } else { write!(out, "\n{output}") }))]
    Solve { name: String, step: Option<String>, output: Box<str>, source: Box<tonic::Status> },
    #[error("BuildKit could not read the base image `{image}` from its registry")]
    BaseImage { image: String, source: Box<tonic::Status> },
    #[error("could not connect to BuildKit")]
    Connection(#[from] hyper::Error),
    #[error("BuildKit did not list its workers")]
    Workers(#[source] Box<tonic::Status>),
    #[error("BuildKit reported no image digest for `{name}`")]
    NoDigest { name: String },
    #[error("no builder runs {platform}{}", if offered.is_empty() { String::new() } else { format!(", the builders run {}", offered.iter().format(", ")) })]
    Unoffered { platform: String, offered: Vec<String> },
    #[error("the build reads the secret `{name}`, which its builder does not hold")]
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

impl From<SourceError> for NEVec<BuildError> {
    fn from(failure: SourceError) -> Self { Self::new(failure.into()) }
}

impl From<EcosystemError> for NEVec<BuildError> {
    fn from(failure: EcosystemError) -> Self { Self::new(failure.into()) }
}
