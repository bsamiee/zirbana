use core::fmt;
use core::net::AddrParseError;
use core::num::NonZero;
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
use crate::networks;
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
    NetworkSettings(NEVec<networks::Setting>),
    ForeignEndpoint(String),
    ForeignNetwork { container: String },
    Volume,
    VolumeUser(String),
    Replacement,
}

impl fmt::Display for Conflict {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, owner } = self;
        let holder = match owner {
            ConflictOwner::Container(id) => ("container", id.as_deref()),
            ConflictOwner::Network(id) => ("network", id.as_deref()),
            _ => ("volume", None),
        };
        match owner {
            ConflictOwner::Container(_) | ConflictOwner::Network(_) | ConflictOwner::Volume => {
                write!(out, "the name `{name}` belongs to a {}{} outside this project: remove or rename it", holder.0, holder.1.map_or_default(|id| format!(" `{id}`")))
            }
            ConflictOwner::NetworkSettings(settings) => write!(out, "network `{name}` differs in {}", settings.iter().format(", ")),
            ConflictOwner::ForeignEndpoint(id) => write!(out, "network `{name}` has an endpoint of container `{id}` outside this change"),
            ConflictOwner::ForeignNetwork { container } => write!(out, "container `{container}` is attached to network `{name}`, which this project does not own"),
            ConflictOwner::VolumeUser(id) => write!(out, "volume `{name}` is attached to container `{id}`"),
            ConflictOwner::Replacement => write!(out, "an interrupted replacement of `{name}` holds containers no recovery explains"),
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
    #[error("Docker reported an invalid address for `{subject}`")]
    Address { subject: String, source: AddrParseError },
    #[error("`{subject}` holds JSON of another shape")]
    Decode { subject: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("could not encode a container configuration as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("{}", _0.iter().format("\n"))]
    Conflict(NEVec<Conflict>),
    #[error("Docker changes have a dependency cycle among {resources:?}")]
    DependencyCycle { resources: Vec<Resource> },
    #[error("Docker still reports `{subject}` after removal")]
    NotRemoved { subject: String },
    #[error("Docker could not publish host port {port} because it is already allocated")]
    PortAllocated { port: NonZero<u16>, source: Error },
    #[error("container `{name}` is not ready: {reason}")]
    NotReady { name: String, reason: NotReady },
    #[error("`{command}` in container `{container}` exited {status}{}", fmt::from_fn(|out| if stderr.is_empty() { Ok(()) } else { write!(out, ": {stderr}") }))]
    Exited { container: String, command: String, status: i64, stderr: String },
    #[error("Docker could not wait for container `{container}`")]
    Wait { container: String, source: Error },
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
    #[error("network namespace of container `{container}` is shared, so its connections are not its own")]
    SharedNetwork { container: String },
    #[error("container `{container}` reported a TCP socket table of another form")]
    SocketTable { container: String },
    #[error("the deadline of container `{container}` moved to {at}")]
    Renewed { container: String, at: jiff::Timestamp },
    #[error("a deadline falls outside the range of a timestamp")]
    Deadline(#[from] jiff::Error),
    #[error("Docker could not pull `{image}`")]
    Pull { image: String, source: Error },
    #[error("Docker could not push `{image}`")]
    Push { image: String, source: Error },
    #[error("`{image}` is not the image {digest}")]
    ImageChanged { image: String, digest: Digest },
    #[error("Docker has no runnable image {digest}")]
    ImageMissing { digest: Digest },
    #[error("Docker could not transfer image {digest}")]
    Transfer { digest: Digest, source: Error },
    #[error("cleanup also failed: {}", report(cleanup.as_ref()))]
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

pub(crate) fn decode<T: serde::de::DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, DockerError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| DockerError::Decode { subject: subject.to_owned(), source })
}

fn report(error: &DockerError) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{error}")?;
        core::iter::successors(core::error::Error::source(error), |cause| cause.source()).try_for_each(|cause| write!(out, ": {cause}"))
    })
}
