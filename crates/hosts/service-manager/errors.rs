use core::fmt;
use core::time::Duration;
use std::error::Report;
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

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Field {
    #[display("name")]
    Name,
    #[display("path")]
    Path,
    #[display("text")]
    Text,
    #[display("working directory")]
    WorkingDirectory,
    #[display("open file limit")]
    OpenFiles,
    #[display("schedule")]
    Schedule,
    #[display("time zone")]
    TimeZone,
    #[display("interval")]
    Interval,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("{manager} cannot run `{service}` with {field} `{}`", found.escape_debug())]
    Unsupported { service: String, field: Field, manager: Manager, found: String },
    #[error("`{service}` was not ready within {}", duration(*within))]
    NotReady { service: String, within: Duration, source: Box<CheckError> },
    #[error("{manager} answered exit {exit} and no status of `{service}`: {output}")]
    Status { manager: Manager, service: String, exit: u32, output: String },
    #[error("other files override {service}: {}", .paths.iter().map(|path| path.display()).format(", "))]
    Overridden { service: ServiceId, paths: NEVec<PathBuf> },
    #[error("these services start after each other: {}", .services.iter().format(", "))]
    DependencyCycle { services: Vec<String> },
    #[error("`{service}` was given more than once")]
    Duplicate { service: String },
    #[error("`{service}` waits on failed services {}", .dependencies.iter().format(", "))]
    FailedDependencies { service: String, dependencies: NEVec<String> },
    #[error("the user manager did not start for `{service}` to outlive its login")]
    Lingering { service: String },
    #[error("`{action}` did not finish within {}", duration(*within))]
    Stalled { action: String, within: Duration },
    #[error("recover the interrupted change in `{}` first", journal.display())]
    Interrupted { journal: PathBuf },
    #[error("the journal names `{}`, which its service does not own", path.display())]
    ForeignJournal { path: PathBuf },
    #[error("{}", .failures.iter().format_with("; ", |failure, emit| emit(&Report::new(failure))))]
    Several { failures: NEVec<Self> },
    #[error("could not encode `{subject}`")]
    Encode { subject: String, source: Box<dyn core::error::Error + Send + Sync> },
    #[error(transparent)]
    Machine(#[from] MachineError),
}

impl From<ServiceError> for NEVec<ServiceError> {
    fn from(value: ServiceError) -> Self { Self::new(value) }
}

impl From<io::Error> for ServiceError {
    fn from(value: io::Error) -> Self { Self::Machine(value.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn duration(within: Duration) -> impl fmt::Display {
    const PRINTER: SpanPrinter = SpanPrinter::new();
    fmt::from_fn(move |formatter| PRINTER.print_unsigned_duration(&within, StdFmtWrite(formatter)).map_err(|_| fmt::Error))
}
