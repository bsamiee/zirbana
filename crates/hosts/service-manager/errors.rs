use core::error::Error;
use core::time::Duration;
use core::{fmt, iter};
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use zirbana_machine::MachineError;

use crate::readiness::CheckError;
use crate::service::ServiceId;
use crate::status::ProcessState;
use crate::supervision::{Check, Field, Manager, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServiceError {
    #[error("{manager} cannot run `{service}` with {field} `{}`", found.escape_debug())]
    Unsupported { service: String, field: Field, manager: Manager, found: String },
    #[error("`{service}` was not ready within {} at {check}", duration(*within))]
    NotReady { service: String, check: Check, within: Duration, source: Box<CheckError> },
    #[error("{manager} has no {scope} instance that reads `{}`", .folder.display())]
    Offline { manager: Manager, scope: Scope, folder: PathBuf },
    #[error("systemd could not {operation}: {error}{}", causes(error))]
    Bus { operation: String, error: Box<zbus::Error> },
    #[error(
        "systemd could not {operation}: {}{}",
        [result, cause].into_iter().filter(|word| !matches!(word.as_str(), "" | "success")).dedup().format(", "),
        if let ProcessState::Ended(status) = process { format!(" ({status})") } else { String::new() }
    )]
    Job { operation: String, result: String, cause: String, process: ProcessState },
    #[error("`{service}` is not a name `{prefix}` owns. Follow a prefix ending in `.` with a lowercase letter, then lowercase letters, digits or hyphens")]
    Unowned { service: String, prefix: String },
    #[error("other files override {service}: {}", .paths.iter().map(|path| path.display()).format(", "))]
    Overridden { service: ServiceId, paths: NEVec<PathBuf> },
    #[error("these services start after each other: {}", .services.iter().format(", "))]
    DependencyCycle { services: Vec<String> },
    #[error("`{service}` was given more than once")]
    Duplicate { service: String },
    #[error("`{service}` waits on failed services {}", .dependencies.iter().format(", "))]
    FailedDependencies { service: String, dependencies: NEVec<String> },
    #[error("recover the interrupted change of {service} first")]
    Interrupted { service: ServiceId },
    #[error(transparent)]
    Machine(#[from] MachineError),
}

impl From<ServiceError> for NEVec<ServiceError> {
    fn from(value: ServiceError) -> Self { Self::new(value) }
}

impl ServiceError {
    pub(crate) fn is_connection_lost(&self) -> bool {
        match self {
            Self::Machine(source) => source.is_connection_lost(),
            Self::Bus { error, .. } => transport(error).is_some_and(|broken| broken.get_ref().and_then(|cause| cause.downcast_ref()).is_none_or(MachineError::is_connection_lost)),
            Self::NotReady { source, .. } => matches!(source.as_ref(), CheckError::Machine(source) if source.is_connection_lost()),
            _ => false,
        }
    }
}

impl From<io::Error> for ServiceError {
    fn from(value: io::Error) -> Self { Self::Machine(value.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn transport(error: &zbus::Error) -> Option<&io::Error> { if let zbus::Error::InputOutput(broken) = error { Some(broken) } else { None } }

fn causes(error: &zbus::Error) -> impl fmt::Display {
    iter::successors(transport(error).and_then(Error::source), |&cause| cause.source()).format_with("", |cause, write| write(&format_args!(": {cause}")))
}

pub(crate) fn duration(within: Duration) -> String { SpanPrinter::new().unsigned_duration_to_string(&within) }
