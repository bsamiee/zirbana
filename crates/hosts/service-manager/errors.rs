use core::fmt;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use jiff::fmt::StdFmtWrite;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use zirbana_machine::MachineError;

use crate::manager::Manager;
use crate::readiness::CheckError;
use crate::service::ServiceId;
use crate::status::ProcessState;
use crate::supervision::{Check, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "snake_case")]
pub enum Field {
    Text,
    WorkingDirectory,
    Memory,
    Cpus,
    OpenFiles,
    After,
    Attempts,
    Readiness,
    StopSignal,
    Schedule,
    TimeZone,
    Logs,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("{manager} cannot run `{service}` with {field} `{}`", found.escape_debug())]
    Unsupported { service: String, field: Field, manager: Manager, found: String },
    #[error("`{service}` was not ready within {} at {check}", duration(*within))]
    NotReady { service: String, check: Check, within: Duration, source: Box<CheckError> },
    #[error("{manager} has no {scope} instance running")]
    Offline { manager: Manager, scope: Scope },
    #[error("systemd could not {operation}")]
    Bus { operation: String, source: Box<zbus::Error> },
    #[error("systemd could not {operation}: {result}, {cause}{}", if let ProcessState::Ended(status) = process { format!(" ({status})") } else { String::new() })]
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
    #[error("recover the interrupted change in `{}` first", journal.display())]
    Interrupted { journal: PathBuf },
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
            Self::Bus { source, .. } => matches!(source.as_ref(), zbus::Error::InputOutput(_)),
            _ => false,
        }
    }
}

impl From<io::Error> for ServiceError {
    fn from(value: io::Error) -> Self { Self::Machine(value.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn duration(within: Duration) -> impl fmt::Display {
    const PRINTER: SpanPrinter = SpanPrinter::new();
    fmt::from_fn(move |formatter| PRINTER.print_unsigned_duration(&within, StdFmtWrite(formatter)).map_err(|_| fmt::Error))
}
