use core::{fmt, iter, net::SocketAddr, num::NonZero};
use std::collections::BTreeSet;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::{path::Path, sync::Arc};

use bollard::errors::Error;
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::image::Digest;
use zirbana_machine::MachineError;
use zirbana_registry::RegistryError;
use zirbana_service_manager::supervision::Signal;
use zirbana_terminal::TerminalError;
use zirbana_terminal::process::CommandError;

use crate::containers::Exit;
use crate::ownership::{Conflict, ConflictReason, Resource};
use crate::ports::{self, ContainerPort};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum NotReady {
    #[display("it exited{}{}", exit.as_ref().map_or_default(|exit| format!(" with {exit}")), appended(output.as_deref()))]
    Exited { exit: Option<Exit>, output: Option<String> },
    #[display("it is paused")]
    Paused,
    #[display("no probe completed before the deadline")]
    Unprobed,
    #[display("`{command}` last exited {status}{}", appended(output.as_deref()))]
    Failed { command: String, status: u32, output: Option<String> },
    #[display("its gRPC server at {server} is not ready: {reason}")]
    Unhealthy { server: SocketAddr, reason: String },
    #[display("the host reached no server at published port {} before the deadline", _0.iter().join(", "))]
    Unpublished(BTreeSet<ContainerPort>),
    #[display("its caller stopped waiting")]
    Abandoned,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("could not reach Docker at `{}`", socket.display())]
pub struct ConnectionError {
    pub socket: Arc<Path>,
    pub source: Arc<MachineError>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DockerError {
    #[error(transparent)]
    Engine(Error),
    #[error("Docker does not support Engine API {}", bollard::API_DEFAULT_VERSION)]
    Outdated { source: Error },
    #[error("Docker keeps its images in the graph driver `{driver}`. Set `\"features\": {{\"containerd-snapshotter\": true}}` in the engine's `daemon.json` and restart it")]
    ImageStore { driver: String },
    #[error("Docker endpoint `{host}` is no local Unix socket")]
    UnsupportedHost { host: String },
    #[error(transparent)]
    Unreachable(#[from] ConnectionError),
    #[error("Docker was asked to change nothing more")]
    Fenced(#[source] io::Error),
    #[error("Docker operation on `{subject}` timed out")]
    TimedOut { subject: String, source: tokio::time::error::Elapsed },
    #[error("Docker reported no `{subject}`")]
    Missing { subject: String },
    #[error("could not parse {subject}")]
    Malformed { subject: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("could not encode a request or a record as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("{}", _0.iter().format("\n"))]
    Conflict(NEVec<Conflict>),
    #[error("{resource} changed since it was observed")]
    InputChanged { resource: Resource },
    #[error("Docker could not publish host port {port} because it is already allocated")]
    PortAllocated { port: NonZero<u16>, source: Error },
    #[error("Docker no longer has the events since {since}. Observe the containers again and follow the events from there")]
    EventsLost { since: jiff::Timestamp },
    #[error("container `{name}` is not ready: {reason}")]
    NotReady { name: String, reason: NotReady },
    #[error("the reaper heard nothing from its owner for too long and removes what it registered")]
    OwnerTimeout,
    #[error("a command in container `{container}` failed")]
    Exited { container: String, source: CommandError },
    #[error("Docker could not {operation} `{subject}`")]
    Operation { operation: &'static str, subject: String, source: Error },
    #[error("output of container `{container}` exceeded {limit} bytes")]
    OutputLimit { container: String, limit: usize },
    #[error("`{path}` in container `{container}` is no regular file")]
    NotRegularFile { container: String, path: String },
    #[error("container `{container}` knows no user or group `{name}`")]
    UnknownAccount { container: String, name: String },
    #[error("container `{container}` has to run before its files can change")]
    Stopped { container: String },
    #[error("the program of container `{container}` ignores SIG{signal}, so it would keep the former file. Reload it by a signal it handles or by a command, or let the file replace the container")]
    IgnoredSignal { container: String, signal: Signal },
    #[error("a container named `{name}` cannot stay beside its replacement")]
    Unretainable { name: String },
    #[error("uploading `{path}` to container `{name}` would overwrite what its {holder} holds")]
    Occupied { name: String, path: String, holder: &'static str },
    #[error("container `{container}` runs with volume `{volume}`")]
    VolumeInUse { volume: String, container: String },
    #[error("network namespace of container `{container}` is shared, so its connections are not its own")]
    SharedNetwork { container: String },
    #[error("a container lifetime must be positive, got {time}")]
    Lifetime { time: jiff::SignedDuration },
    #[error("`{image}` is not the image {digest}")]
    ImageChanged { image: String, digest: Digest },
    #[error("{}", _0.iter().map(Report::new).format("\n"))]
    Independent(NEVec<Self>),
    #[error("{}\ncleanup also failed: {}", Report::new(failure.as_ref()), Report::new(cleanup.as_ref()))]
    Cleanup { failure: Box<Self>, cleanup: Box<Self> },
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error(transparent)]
    Io(io::Error),
}

impl DockerError {
    pub const fn status(&self) -> Option<u16> {
        match self {
            Self::Engine(source) | Self::Outdated { source } | Self::PortAllocated { source, .. } | Self::Operation { source, .. }
                if let Error::DockerResponseServerError { status_code, .. } = source =>
                Some(*status_code),
            Self::Cleanup { failure, .. } => failure.status(),
            _ => None,
        }
    }

    pub fn kind(&self) -> ErrorKind {
        let is_lasting = |kind: &ErrorKind| {
            matches!(kind, ErrorKind::AlreadyExists | ErrorKind::FileTooLarge | ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied)
        };
        match self {
            Self::Independent(failures) => failures.iter().map(Self::kind).find(is_lasting).unwrap_or_else(|| failures.first().kind()),
            Self::Cleanup { failure, .. } => failure.kind(),
            Self::Unreachable(_) if self.is_stopped() => ErrorKind::ConnectionRefused,
            Self::Unreachable(ConnectionError { source, .. }) => source.kind(),
            Self::Engine(Error::IOError { err }) | Self::Operation { source: Error::IOError { err }, .. } | Self::Io(err) => err.kind(),
            Self::Fenced(source) | Self::Terminal(TerminalError { source, .. }) => source.kind(),
            Self::Machine(source) => source.kind(),
            Self::Registry(source) => source.kind(),
            Self::Engine(Error::RequestTimeoutError) | Self::OwnerTimeout | Self::TimedOut { .. } => ErrorKind::TimedOut,
            Self::Engine(_) | Self::Operation { .. } => answered(self.status()),
            Self::Conflict(conflicts) if conflicts.iter().all(|conflict| matches!(conflict.reason, ConflictReason::Session(_))) => ErrorKind::ResourceBusy,
            Self::ImageChanged { .. } | Self::InputChanged { .. } | Self::PortAllocated { .. } | Self::VolumeInUse { .. } => ErrorKind::ResourceBusy,
            Self::Conflict(_) | Self::Occupied { .. } => ErrorKind::AlreadyExists,
            Self::Encode(_) | Self::Malformed { .. } => ErrorKind::InvalidData,
            Self::OutputLimit { .. } => ErrorKind::FileTooLarge,
            Self::Exited { .. }
            | Self::IgnoredSignal { .. }
            | Self::ImageStore { .. }
            | Self::Lifetime { .. }
            | Self::NotRegularFile { .. }
            | Self::Outdated { .. }
            | Self::SharedNetwork { .. }
            | Self::Stopped { .. }
            | Self::UnknownAccount { .. }
            | Self::Unretainable { .. }
            | Self::UnsupportedHost { .. } => ErrorKind::InvalidInput,
            Self::EventsLost { .. } | Self::Missing { .. } | Self::NotReady { .. } => ErrorKind::Other,
        }
    }

    pub fn is_transient(&self) -> bool { self.is_disconnected() || self.status().is_some_and(|status| status >= 500) || matches!(self.kind(), ErrorKind::ResourceBusy | ErrorKind::TimedOut) }

    pub fn is_stopped(&self) -> bool {
        match self {
            Self::Independent(failures) => failures.iter().all(Self::is_stopped),
            Self::Unreachable(ConnectionError { source, .. }) => !matches!(**source, MachineError::Connection(_)) && matches!(source.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused),
            _ => false,
        }
    }

    pub fn is_disconnected(&self) -> bool {
        match self {
            Self::Independent(failures) => failures.iter().all(Self::is_disconnected),
            Self::Machine(MachineError::Connection(refusal)) => refusal.is_retryable(),
            Self::Unreachable(ConnectionError { source, .. }) => match &**source {
                MachineError::Connection(refusal) => refusal.is_retryable(),
                MachineError::Command { .. } => false,
                source => source.kind() != ErrorKind::PermissionDenied,
            },
            Self::Engine(Error::IOError { err }) | Self::Operation { source: Error::IOError { err }, .. } | Self::Io(err) => err.kind() != ErrorKind::InvalidData,
            Self::TimedOut { .. } | Self::Engine(Error::HyperResponseError { .. }) | Self::Operation { source: Error::HyperResponseError { .. }, .. } => true,
            refused => matches!(refused.status(), Some(502..=504)),
        }
    }

    pub fn exited(container: &str) -> impl Fn(CommandError) -> Self { move |source| Self::Exited { container: container.to_owned(), source } }

    pub fn missing(subject: impl Into<String>) -> Self { Self::Missing { subject: subject.into() } }

    pub(crate) fn malformed(subject: impl Into<String>, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> Self { Self::Malformed { subject: subject.into(), source: source.into() } }

    pub(crate) fn operation(operation: &'static str, subject: impl fmt::Display) -> impl FnOnce(Error) -> Self {
        move |source| match Self::from(source) {
            Self::Engine(source) => Self::Operation { operation, subject: subject.to_string(), source },
            other => other,
        }
    }

    pub fn failures(&self) -> impl Iterator<Item = &Self> {
        match self {
            Self::Independent(failures) => Either::Left(failures.iter()),
            failure => Either::Right(iter::once(failure)),
        }
    }

    pub fn beside(self, others: impl IntoIterator<Item = Self>) -> Self {
        let mut failures = NEVec::from(self);
        failures.extend(others.into_iter().flat_map(NEVec::<Self>::from));
        match failures.len().get() {
            1 => failures.into_nonempty_iter().next().0,
            _ => Self::Independent(failures),
        }
    }

    pub fn all(failures: impl IntoIterator<Item = Self>) -> Result<(), Self> { failures.into_iter().reduce(|first, next| first.beside([next])).map_or(Ok(()), Err) }

    pub(crate) fn gather<T>(results: impl IntoIterator<Item = Result<T, Self>>) -> Result<Vec<T>, Self> {
        let (done, failures): (Vec<_>, Vec<_>) = results.into_iter().partition_result();
        Self::all(failures).map(|()| done)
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
            Error::IOError { err } => match Self::from(err) {
                Self::Io(err) => Self::Engine(Error::IOError { err }),
                reached => reached,
            },
            source => match &source {
                Error::DockerResponseServerError { status_code: 400, message } if message.contains(" is too new") => Self::Outdated { source },
                Error::DockerResponseServerError { status_code: 500, message } if let Some(port) = ports::allocated(message) => Self::PortAllocated { port, source },
                _ => lost_connection(&source).map_or(Self::Engine(source), Self::Unreachable),
            },
        }
    }
}

impl From<Conflict> for DockerError {
    fn from(conflict: Conflict) -> Self { Self::Conflict(NEVec::new(conflict)) }
}

impl From<ConnectionError> for io::Error {
    fn from(failure: ConnectionError) -> Self { Self::new(failure.source.kind(), failure) }
}

impl From<io::Error> for DockerError {
    fn from(source: io::Error) -> Self {
        let own = source.downcast::<Self>().or_else(|other| other.downcast::<Error>().map(Self::from));
        own.unwrap_or_else(|other| lost_connection(&other).map_or(Self::Io(other), Self::Unreachable))
    }
}

impl From<DockerError> for NEVec<DockerError> {
    fn from(failure: DockerError) -> Self {
        match failure {
            DockerError::Independent(failures) => failures,
            failure => Self::new(failure),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn answered(status: Option<u16>) -> ErrorKind {
    match status {
        Some(401 | 403) => ErrorKind::PermissionDenied,
        Some(404) => ErrorKind::NotFound,
        Some(408) => ErrorKind::TimedOut,
        Some(409 | 412 | 429) => ErrorKind::ResourceBusy,
        Some(400..500) => ErrorKind::InvalidInput,
        _ => ErrorKind::Other,
    }
}

fn appended(output: Option<&str>) -> String { output.map(str::trim_end).filter(|output| !output.is_empty()).map_or_default(|output| format!(": {output}")) }

fn lost_connection(error: &(dyn core::error::Error + 'static)) -> Option<ConnectionError> {
    iter::successors(Some(error), |cause| cause.source()).find_map(|cause| {
        let cause = cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).map_or(cause, |inner| inner);
        cause.downcast_ref::<ConnectionError>().cloned()
    })
}

pub(crate) fn allow_missing<T>(answer: Result<T, Error>) -> Result<Option<T>, DockerError> {
    match answer {
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(None),
        answer => Ok(answer.map(Some)?),
    }
}

pub(crate) fn reject_conflicts(conflicts: Vec<Conflict>) -> Result<(), DockerError> { NEVec::try_from_vec(conflicts).map_or(Ok(()), |conflicts| Err(DockerError::Conflict(conflicts))) }

pub(crate) fn decode<T: serde::de::DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, DockerError> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json).map_err(|source| DockerError::malformed(subject, source))?;
    json.end().map(|()| value).map_err(|source| DockerError::malformed(subject, source))
}
