use core::fmt;
use core::num::NonZero;
use std::error::Report;
use std::io;
use std::path::PathBuf;

use bollard::errors::Error;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use zirbana_registry::RegistryError;

use crate::client::transport::carried;
use crate::containers::health::NotReady;
use crate::containers::ports;
use crate::projects::plan::Resource;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub name: String,
    pub owner: ConflictOwner,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictOwner {
    Container(Option<String>),
    Network(Option<String>),
    NetworkSettings(NEVec<String>),
    ForeignEndpoint(String),
    ForeignNetwork { container: String },
    Volume,
    Replacement,
    Serving,
}

impl fmt::Display for Conflict {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, owner } = self;
        let mut outside = |kind: &str, id: Option<&String>| {
            write!(out, "the name `{name}` belongs to a {kind}{} outside this project: remove or rename it", id.map_or_default(|id| format!(" `{}`", id.get(..12).unwrap_or(id))))
        };
        match owner {
            ConflictOwner::Container(id) => outside("container", id.as_ref()),
            ConflictOwner::Network(id) => outside("network", id.as_ref()),
            ConflictOwner::Volume => outside("volume", None),
            ConflictOwner::NetworkSettings(settings) => write!(out, "network `{name}` differs in {}", settings.iter().format(", ")),
            ConflictOwner::ForeignEndpoint(id) => write!(out, "network `{name}` has an endpoint of container `{id}` outside this change"),
            ConflictOwner::ForeignNetwork { container } => write!(out, "container `{container}` is attached to network `{name}`, which this project does not own"),
            ConflictOwner::Replacement => write!(out, "an unfinished replacement of `{name}` holds containers this change cannot settle"),
            ConflictOwner::Serving => write!(out, "clients still use both `{name}` and its predecessor"),
        }
    }
}

impl From<Conflict> for DockerError {
    fn from(conflict: Conflict) -> Self { Self::Conflict(NEVec::new(conflict)) }
}

#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error(transparent)]
    Engine(Error),
    #[error("Docker does not support Engine API {}", bollard::API_DEFAULT_VERSION)]
    Outdated { source: Error },
    #[error("Docker keeps its images in the graph driver `{driver}`. Set `\"features\": {{\"containerd-snapshotter\": true}}` in the engine's `daemon.json` and restart it")]
    ImageStore { driver: String },
    #[error("Docker endpoint `{host}` is no local Unix socket")]
    UnsupportedHost { host: String },
    #[error("could not reach `{}`", socket.display())]
    Unreachable { socket: PathBuf, source: io::Error },
    #[error("no Docker daemon answers `{}`", socket.display())]
    Stopped { socket: PathBuf },
    #[error("Docker operation on `{subject}` timed out")]
    TimedOut { subject: String, source: tokio::time::error::Elapsed },
    #[error("Docker reported no value for `{subject}`")]
    Missing { subject: String },
    #[error("Docker reported a malformed {subject}")]
    Malformed { subject: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("`{subject}` holds JSON of another shape")]
    Decode { subject: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("could not encode a container configuration as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("{}", _0.iter().format("\n"))]
    Conflict(NEVec<Conflict>),
    #[error("{resource} changed since it was observed")]
    InputChanged { resource: Resource },
    #[error("{resource} stays as it was, as a change it needs failed")]
    Withheld { resource: Resource },
    #[error("Docker could not publish host port {port} because it is already allocated")]
    PortAllocated { port: NonZero<u16>, source: Error },
    #[error("container `{name}` is not ready: {reason}")]
    NotReady { name: String, reason: NotReady },
    #[error("`{command}` in container `{container}` exited {status}{}", fmt::from_fn(|out| if stderr.is_empty() { Ok(()) } else { write!(out, ": {stderr}") }))]
    Exited { container: String, command: String, status: i64, stderr: String },
    #[error("Docker could not {operation} `{subject}`")]
    Operation { operation: &'static str, subject: String, source: Error },
    #[error("output of container `{container}` exceeded {limit} bytes")]
    OutputLimit { container: String, limit: usize },
    #[error("`{path}` names no file inside a container")]
    InvalidPath { path: String },
    #[error("`{path}` in container `{container}` is no regular file")]
    NotRegularFile { container: String, path: String },
    #[error("a container named `{name}` cannot stay beside its replacement")]
    Unretainable { name: String },
    #[error("uploading `{path}` to the candidate for `{name}` would overwrite its predecessor's storage")]
    SharedUpload { name: String, path: String },
    #[error("the image of container `{name}` already holds `{path}`")]
    Occupied { name: String, path: String },
    #[error("network namespace of container `{container}` is shared, so its connections are not its own")]
    SharedNetwork { container: String },
    #[error("a deadline falls outside the range of a timestamp")]
    Deadline(#[from] jiff::Error),
    #[error("a container lifetime must be positive, got {time}")]
    Lifetime { time: jiff::SignedDuration },
    #[error("`{image}` is not the image {digest}")]
    ImageChanged { image: String, digest: Digest },
    #[error("Docker has no runnable image `{image}`")]
    ImageMissing { image: String },
    #[error("cleanup also failed: {}", Report::new(cleanup.as_ref()))]
    Cleanup {
        #[source]
        failure: Box<Self>,
        cleanup: Box<Self>,
    },
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[cfg(feature = "ssh")]
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl DockerError {
    pub(crate) fn missing(subject: impl Into<String>) -> Self { Self::Missing { subject: subject.into() } }

    pub(crate) fn malformed(subject: impl Into<String>, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> Self { Self::Malformed { subject: subject.into(), source: source.into() } }

    pub(crate) fn operation(operation: &'static str, subject: impl fmt::Display) -> impl FnOnce(Error) -> Self {
        let subject = subject.to_string();
        move |source| match Self::from(source) {
            Self::Engine(source) => Self::Operation { operation, subject, source },
            other => other,
        }
    }

    pub(crate) fn cleaned<T>(result: Result<T, Self>, cleanup: Result<(), Self>) -> Result<T, Self> {
        match (result, cleanup) {
            (Err(failure), Err(cleanup)) => Err(Self::Cleanup { failure: Box::new(failure), cleanup: Box::new(cleanup) }),
            (result, cleanup) => result.and_then(|value| cleanup.map(|()| value)),
        }
    }
}

impl From<Error> for DockerError {
    fn from(source: Error) -> Self {
        match source {
            Error::DockerResponseServerError { status_code: 400, message } if message.strip_prefix("client version ").is_some_and(|rest| rest.contains(" is too new")) =>
                Self::Outdated { source: Error::DockerResponseServerError { status_code: 400, message } },
            Error::DockerResponseServerError { status_code: 500, message } if let Some(port) = ports::allocated(&message) =>
                Self::PortAllocated { port, source: Error::DockerResponseServerError { status_code: 500, message } },
            Error::IOError { err } => match err.downcast::<Self>() {
                Ok(held) => held,
                Err(other) => carried(&other).unwrap_or(Self::Engine(Error::IOError { err: other })),
            },
            Error::HyperResponseError { err } => carried(&err).unwrap_or(Self::Engine(Error::HyperResponseError { err })),
            other => Self::Engine(other),
        }
    }
}

impl From<DockerError> for NEVec<DockerError> {
    fn from(failure: DockerError) -> Self { Self::new(failure) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn found<T>(answer: Result<T, Error>) -> Result<Option<T>, DockerError> {
    match answer {
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(None),
        answer => Ok(answer.map(Some)?),
    }
}

pub(crate) fn all(failures: Vec<DockerError>) -> Result<(), NEVec<DockerError>> { NEVec::try_from_vec(failures).map_or(Ok(()), Err) }

pub(crate) fn unclaimed(conflicts: Vec<Conflict>) -> Result<(), DockerError> { NEVec::try_from_vec(conflicts).map_or(Ok(()), |conflicts| Err(DockerError::Conflict(conflicts))) }

pub(crate) fn decode<T: serde::de::DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, DockerError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| DockerError::Decode { subject: subject.to_owned(), source })
}
