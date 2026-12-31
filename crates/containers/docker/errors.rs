use core::{fmt, iter, net::SocketAddr, num::NonZero};
use std::collections::BTreeSet;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::{path::Path, sync::Arc};

use bollard::errors::Error;
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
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
    #[display("it {}{}", exit.as_ref().map_or_else(|| "exited".to_owned(), ToString::to_string), appended(output.as_deref()))]
    Exited { exit: Option<Exit>, output: Option<String> },
    #[display("it is paused")]
    Paused,
    #[display("no probe completed before the deadline")]
    Unprobed,
    #[display("{_0}")]
    Failed(CommandError),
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
    #[error("Docker could not {operation} `{subject}`")]
    Operation { operation: &'static str, subject: String, source: Error },
    #[error(transparent)]
    Unreachable(#[from] ConnectionError),
    #[error("Docker operation on `{subject}` timed out")]
    TimedOut { subject: String },
    #[error("Docker was asked to change nothing more")]
    Fenced(#[source] io::Error),
    #[error("Docker reported no `{subject}`")]
    Missing { subject: String },
    #[error("could not read {subject}")]
    Malformed { subject: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("Docker keeps its images in the graph driver `{driver}`. Set `\"features\": {{\"containerd-snapshotter\": true}}` in the engine's `daemon.json` and restart it")]
    ImageStore { driver: String },
    #[error("{}", _0.iter().format("\n"))]
    Conflict(NEVec<Conflict>),
    #[error("{resource} changed since it was observed")]
    InputChanged { resource: Resource },
    #[error("container `{container}` runs with volume `{volume}`")]
    VolumeInUse { volume: String, container: String },
    #[error("a container named `{name}` cannot stay beside its replacement")]
    Unretainable { name: String },
    #[error("uploading `{path}` to container `{name}` would overwrite what its {holder} holds")]
    Occupied { name: String, path: String, holder: &'static str },
    #[error("the program of container `{container}` ignores SIG{signal}, so it would keep the former file. Reload it by a signal it handles or by a command, or let the file replace the container")]
    IgnoredSignal { container: String, signal: Signal },
    #[error("container `{name}` is not ready: {reason}")]
    NotReady { name: String, reason: NotReady },
    #[error("a command in container `{container}` failed")]
    Exited { container: String, source: CommandError },
    #[error("the reaper heard nothing from its owner for too long and removes what it registered")]
    OwnerTimeout,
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
}

impl DockerError {
    pub(crate) fn answer(&self) -> Option<(u16, &str)> {
        match self {
            Self::Engine(source) | Self::Operation { source, .. } if let Error::DockerResponseServerError { status_code, message } = source => Some((*status_code, message)),
            Self::Cleanup { failure, .. } => failure.answer(),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<u16> { self.answer().map(|(status, _)| status) }

    pub fn allocated_port(&self) -> Option<NonZero<u16>> { self.answer().and_then(|(_, message)| ports::allocated(message)) }

    pub fn is_outdated(&self) -> bool { self.answer().is_some_and(|(status, message)| status == 400 && message.contains(" is too new")) }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Independent(failures) => failures.iter().map(Self::kind).find(|kind| is_lasting(*kind)).unwrap_or_else(|| failures.first().kind()),
            Self::Cleanup { failure, .. } => failure.kind(),
            Self::Engine(_) | Self::Operation { .. } if self.allocated_port().is_some() => ErrorKind::ResourceBusy,
            Self::Engine(source) | Self::Operation { source, .. } => answered(source),
            Self::Unreachable(ConnectionError { source, .. }) => match source.kind() {
                ErrorKind::NotFound | ErrorKind::ResourceBusy => ErrorKind::ConnectionRefused,
                kind => kind,
            },
            Self::Fenced(source) | Self::Terminal(TerminalError { source, .. }) => source.kind(),
            Self::Malformed { source, .. } => source.downcast_ref::<io::Error>().map_or(ErrorKind::InvalidData, io::Error::kind),
            Self::Machine(source) => source.kind(),
            Self::Registry(source) => source.kind(),
            Self::TimedOut { .. } => ErrorKind::TimedOut,
            Self::OwnerTimeout => ErrorKind::Interrupted,
            Self::Conflict(conflicts) if conflicts.iter().all(|conflict| matches!(conflict.reason, ConflictReason::Session(_))) => ErrorKind::ResourceBusy,
            Self::InputChanged { .. } | Self::VolumeInUse { .. } => ErrorKind::ResourceBusy,
            Self::Conflict(_) | Self::Occupied { .. } => ErrorKind::AlreadyExists,
            Self::Exited { .. } | Self::IgnoredSignal { .. } | Self::ImageStore { .. } | Self::Unretainable { .. } => ErrorKind::InvalidInput,
            Self::Missing { .. } | Self::NotReady { .. } => ErrorKind::Other,
        }
    }

    pub fn is_transient(&self) -> bool { !is_lasting(self.kind()) }

    pub fn is_stopped(&self) -> bool { self.failures().all(|failure| matches!(failure, Self::Unreachable(_)) && failure.kind() == ErrorKind::ConnectionRefused) }

    pub fn is_disconnected(&self) -> bool {
        self.failures().all(|failure| {
            matches!(
                failure.kind(),
                ErrorKind::BrokenPipe
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkDown
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::NotConnected
                    | ErrorKind::TimedOut
                    | ErrorKind::UnexpectedEof
            )
        })
    }

    pub fn exited(container: &str) -> impl Fn(CommandError) -> Self { move |source| Self::Exited { container: container.to_owned(), source } }

    pub fn missing(subject: impl fmt::Display) -> Self { Self::Missing { subject: subject.to_string() } }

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

    pub(crate) async fn undone<T>(result: Result<T, Self>, undo: impl Future<Output = Result<(), Self>>) -> Result<T, Self> {
        match result {
            Err(failure) => Self::cleaned(Err(failure), undo.await),
            done => done,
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
    fn from(source: Error) -> Self { if let Error::IOError { err } = source { err.into() } else { Self::Engine(source) } }
}

impl From<serde_json::Error> for DockerError {
    fn from(source: serde_json::Error) -> Self { Self::Engine(source.into()) }
}

impl From<Conflict> for DockerError {
    fn from(conflict: Conflict) -> Self { Self::Conflict(NEVec::new(conflict)) }
}

impl From<DockerError> for io::Error {
    fn from(failure: DockerError) -> Self { Self::new(failure.kind(), failure) }
}

impl From<ConnectionError> for io::Error {
    fn from(failure: ConnectionError) -> Self { Self::new(failure.source.kind(), failure) }
}

impl From<io::Error> for DockerError {
    fn from(source: io::Error) -> Self {
        let own = source.downcast::<Self>().or_else(|other| other.downcast::<ConnectionError>().map(Self::Unreachable)).or_else(|other| other.downcast::<Error>().map(Self::from));
        own.unwrap_or_else(|err| Self::Engine(Error::IOError { err }))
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

const fn is_lasting(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::AlreadyExists | ErrorKind::FileTooLarge | ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied)
}

fn answered(source: &Error) -> ErrorKind {
    match source {
        Error::DockerResponseServerError { status_code, .. } => match status_code {
            401 | 403 => ErrorKind::PermissionDenied,
            404 => ErrorKind::NotFound,
            409 | 412 | 429 => ErrorKind::ResourceBusy,
            400..500 => ErrorKind::InvalidInput,
            502..=504 => ErrorKind::ConnectionAborted,
            _ => ErrorKind::Other,
        },
        Error::IOError { err } if err.kind() != ErrorKind::Other => err.kind(),
        Error::HyperResponseError { .. } | Error::IOError { .. } => ErrorKind::ConnectionAborted,
        Error::JsonSerdeError { .. } => ErrorKind::InvalidData,
        _ => ErrorKind::Other,
    }
}

fn appended(output: Option<&str>) -> String { output.map(str::trim_end).filter(|output| !output.is_empty()).map_or_default(|output| format!(": {output}")) }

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
