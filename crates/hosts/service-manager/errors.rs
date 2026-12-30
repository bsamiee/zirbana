use core::{error::Error, fmt, iter, time::Duration};
use std::io::{self, ErrorKind};
use std::{collections::BTreeSet, path::PathBuf};

use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::time::error::Elapsed;
use zirbana_machine::MachineError;

use crate::health::HealthError;
use crate::schedule::duration;
use crate::service::ServiceId;
use crate::status::{LoadState, ProcessState};
use crate::supervision::{Check, Field, Manager, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckError {
    #[error("the service's process ended")]
    ProcessEnded,
    #[error("it accepts no connection")]
    Connect(#[from] io::Error),
    #[error("HTTP cannot state its address")]
    Request(#[from] http::Error),
    #[error("it broke off before its answer ended")]
    Exchange(#[from] hyper::Error),
    #[error("it answered {status}: {body}")]
    Answered { status: StatusCode, body: String },
    #[error("it gave no answer")]
    Stalled,
    #[error(transparent)]
    Health(#[from] HealthError),
    #[error(transparent)]
    Machine(#[from] MachineError),
}

impl From<Elapsed> for CheckError {
    fn from(_: Elapsed) -> Self { Self::Stalled }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServiceError {
    #[error("{manager} cannot run `{service}` with {field} `{}`", value.escape_debug())]
    Unsupported { service: String, field: Field, manager: Manager, value: String },
    #[error("`{service}` was not ready within {} at {check}", duration(*within))]
    NotReady { service: String, check: Check, within: Duration, source: Box<CheckError> },
    #[error("{manager} has no {scope} instance that reads `{}`", .folder.display())]
    Offline { manager: Manager, scope: Scope, folder: PathBuf },
    #[error("systemd could not {operation}: {error}{}", causes(error))]
    Bus { operation: String, error: Box<zbus::Error> },
    #[error(
        "systemd could not {operation}: {}{}",
        [result, cause].into_iter().filter(|word| !matches!(word.as_str(), "" | "success")).dedup().format(", "),
        ending(*process)
    )]
    Job { operation: String, result: String, cause: String, process: ProcessState },
    #[error(
        "systemd does not use `{unit}` as installed: it is {state}{}{}",
        if overrides.is_empty() { "" } else { " with settings of " },
        overrides.iter().map(|path| path.display()).format(", ")
    )]
    NotLoaded { unit: String, state: LoadState, overrides: Vec<PathBuf> },
    #[error("`{service}` is not a name `{prefix}` owns. Follow a prefix ending in `.` with a lowercase letter, then lowercase letters, digits or hyphens")]
    Unowned { service: String, prefix: String },
    #[error("other files override {service}: {}", .paths.iter().map(|path| path.display()).format(", "))]
    Overridden { service: ServiceId, paths: NEVec<PathBuf> },
    #[error("a file that no service of its scope recorded is at `{}`, where {service} declares its own", .path.display())]
    ForeignFile { service: ServiceId, path: PathBuf },
    #[error("{} cannot share `{}`: they declare different contents or run in different scopes", .services.iter().format(" and "), .path.display())]
    ContestedFile { path: PathBuf, services: [ServiceId; 2] },
    #[error("`{service}` ended while it reloaded its files{}", ending(*process))]
    ReloadEnded { service: String, process: ProcessState },
    #[error("these services start after each other: {}", .services.iter().format(", "))]
    DependencyCycle { services: Vec<String> },
    #[error("`{service}` was given more than once")]
    Duplicate { service: String },
    #[error("`{service}` waits on failed services {}", .dependencies.iter().format(", "))]
    FailedDependencies { service: String, dependencies: NEVec<String> },
    #[error("the former version of {service} did not return")]
    NotRestored { service: ServiceId, source: Box<Self> },
    #[error("another change of {service} is unfinished")]
    Unfinished { service: ServiceId },
    #[error(transparent)]
    Machine(#[from] MachineError),
}

impl From<ServiceError> for NEVec<ServiceError> {
    fn from(value: ServiceError) -> Self { Self::new(value) }
}

impl ServiceError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Machine(source) => source.kind(),
            Self::Unfinished { .. } => ErrorKind::ResourceBusy,
            Self::Unsupported { .. } => ErrorKind::Unsupported,
            Self::ForeignFile { .. } => ErrorKind::AlreadyExists,
            Self::ContestedFile { .. } | Self::DependencyCycle { .. } | Self::Duplicate { .. } | Self::Overridden { .. } | Self::Unowned { .. } => ErrorKind::InvalidInput,
            Self::Offline { .. } => ErrorKind::NotConnected,
            Self::Bus { .. } | Self::FailedDependencies { .. } | Self::Job { .. } | Self::NotLoaded { .. } | Self::NotReady { .. } | Self::NotRestored { .. } | Self::ReloadEnded { .. } =>
                ErrorKind::Other,
        }
    }

    pub(crate) fn is_connection_lost(&self) -> bool {
        match self {
            Self::Machine(source) => source.is_connection_lost(),
            Self::Bus { error, .. } => match error.as_ref() {
                zbus::Error::FDO(source) => matches!(source.as_ref(), zbus::fdo::Error::NoReply(_) | zbus::fdo::Error::Disconnected(_) | zbus::fdo::Error::TimedOut(_) | zbus::fdo::Error::Timeout(_)),
                zbus::Error::InputOutput(broken) => broken.get_ref().and_then(|cause| cause.downcast_ref()).is_none_or(MachineError::is_connection_lost),
                _ => false,
            },
            Self::NotRestored { source, .. } => source.is_connection_lost(),
            Self::NotReady { source, .. } => matches!(source.as_ref(), CheckError::Machine(source) if source.is_connection_lost()),
            _ => false,
        }
    }
}

impl From<io::Error> for ServiceError {
    fn from(value: io::Error) -> Self { Self::Machine(value.into()) }
}

#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) services: BTreeSet<String>,
    pub(crate) error: ServiceError,
}

impl Failure {
    pub(crate) fn new<'id>(ids: impl IntoIterator<Item = &'id ServiceId>, error: ServiceError) -> Self { Self { services: ids.into_iter().map(|id| id.name.clone()).collect(), error } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ending(process: ProcessState) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match process {
        ProcessState::Ended(status) => write!(formatter, " ({status})"),
        ProcessState::NotLoaded | ProcessState::Running { .. } => Ok(()),
    })
}

fn io_error(error: &zbus::Error) -> Option<&io::Error> {
    match error {
        zbus::Error::InputOutput(source) => Some(source),
        _ => None,
    }
}

fn causes(error: &zbus::Error) -> impl fmt::Display {
    iter::successors(io_error(error).and_then(Error::source), |&cause| cause.source()).format_with("", |cause, write| write(&format_args!(": {cause}")))
}
