use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;

use http::StatusCode;
use itertools::Itertools;
use jiff::fmt::StdFmtWrite;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use zirbana_document::error::Refusal;
use zirbana_document::host::{Os, Supervisor};
use zirbana_ssh::SshError;

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("port {port}")]
    Probe { port: NonZero<u16> },
    #[display("`{command}`")]
    Command { command: String },
    #[display("reconciliation receipt `{}`", path.display())]
    Receipt { path: PathBuf },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("daemon `{name}` passed no probe within {}", duration(.within))]
    Missed { name: String, within: Duration, source: Box<Self> },
    #[error("daemon `{name}` exited before passing its readiness probe")]
    ProcessEnded { name: String },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error("`{command}` exited {status}{}", detail(.said))]
    Exited { command: String, status: i32, said: String },
    #[error("`{command}` ended by the signal {signal}{}", detail(.said))]
    Signalled { command: String, signal: String, said: String },
    #[error("`{command}` on `{host}` printed no SHA-256 digest")]
    Undigested { host: String, command: String, source: hex::FromHexError },
    #[error("{supervisor} answered exit {exit} and no status of job `{label}`: {output}")]
    Status { supervisor: Supervisor, label: String, exit: u32, output: String },
    #[error("{call} accepts no connection")]
    Connect { call: Call, source: io::Error },
    #[error("{call} is a request HTTP cannot state")]
    Request { call: Call, source: http::Error },
    #[error("{call} broke off before its answer ended")]
    Exchange { call: Call, source: hyper::Error },
    #[error("{call} answered {status}{}", detail(.body))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} gave no answer within {}", duration(.within))]
    Stalled { call: Call, within: Duration },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{}` is no UTF-8, where a supervisor's file holds each path as text", path.display())]
    NonUtf8Path { path: PathBuf },
    #[error("could not encode reconciliation receipt `{}`", path.display())]
    Journal { path: PathBuf, source: serde_json::Error },
    #[error("could not encode launchd job `{name}`")]
    PropertyList { name: String, source: plist::Error },
    #[error("could not encode readiness probe of `{name}`")]
    ProbeEncoding { name: String, source: serde_json::Error },
    #[error("{platform:?} cannot schedule a job at {}", .patterns.iter().format_with(", ", |pattern, emit| emit(&format_args!("`{pattern}`"))))]
    Schedule { platform: Os, patterns: NEVec<String> },
    #[error("{platform:?} cannot schedule a job in the explicit time zone {zone}")]
    ScheduleTimeZone { platform: Os, zone: String },
    #[error("{platform:?} cannot schedule a recurring job every {}", duration(.every))]
    Interval { platform: Os, every: Duration },
    #[error("external overrides apply to `{name}` in {scope} scope: {}", .paths.iter().map(|path| path.display()).format(", "))]
    Overrides { name: String, scope: zirbana_document::host::Scope, paths: NEVec<PathBuf> },
    #[error("a dependency cycle prevents scheduling {}", .jobs.iter().format(", "))]
    Dependencies { jobs: NEVec<zirbana_document::names::Name> },
    #[error("`{name}` was declared more than once for this supervisor")]
    DuplicateJob { name: String },
    #[error("could not reconcile `{name}` after failed dependencies {}", .dependencies.iter().format(", "))]
    BlockedBy { name: String, dependencies: NEVec<String> },
    #[error("the remote user manager could not persist `{name}` after logout")]
    UserManager { name: String },
    #[error("recover `{}` before planning another reconciliation", path.display())]
    Pending { path: PathBuf },
    #[error("reconciliation could not settle: {}", .failures.iter().format_with("; ", |failure, emit| emit(&Report::new(failure))))]
    Settlement { failures: Vec<Self> },
    #[error("`{}` is outside the reconciled unit's receipt", path.display())]
    ForeignReceipt { path: PathBuf },
    #[error(
        "the value `{}` would end its unit's line early or carry it onto the next: it holds a line break, a carriage return, or a NUL, or ends in an \
         unpaired backslash",
        value.escape_debug()
    )]
    Broken { value: String },
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Ssh(#[from] SshError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl SupervisorError {
    pub(crate) fn ended(command: String, status: ExitStatus, said: &[u8]) -> Self {
        let said = String::from_utf8_lossy(said).into_owned();
        match (status.code(), status.signal()) {
            (Some(status), _) => Self::Exited { command, status, said },
            (None, Some(signal)) => Self::Signalled { command, signal: signal.to_string(), said },
            (None, None) => Self::Signalled { command, signal: status.to_string(), said },
        }
    }
}

impl From<SupervisorError> for NEVec<SupervisorError> {
    fn from(value: SupervisorError) -> Self { Self::new(value) }
}

impl From<&SupervisorError> for ExitCode {
    fn from(value: &SupervisorError) -> Self {
        match value {
            SupervisorError::Pending { .. } | SupervisorError::Settlement { .. } => Self::TempFail,
            SupervisorError::ForeignReceipt { .. }
            | SupervisorError::Schedule { .. }
            | SupervisorError::ScheduleTimeZone { .. }
            | SupervisorError::Interval { .. }
            | SupervisorError::Overrides { .. }
            | SupervisorError::Dependencies { .. }
            | SupervisorError::DuplicateJob { .. }
            | SupervisorError::NonUtf8Path { path: _ }
            | SupervisorError::Broken { value: _ }
            | SupervisorError::Refused(_)
            | SupervisorError::Request { call: Call::Probe { port: _ }, source: _ } => Self::DataErr,
            SupervisorError::Missed { source, .. } => match source.as_ref() {
                SupervisorError::Connect { source: error, .. } if error.kind() == io::ErrorKind::ConnectionRefused => Self::Unavailable,
                other => other.into(),
            },
            SupervisorError::ProcessEnded { .. }
            | SupervisorError::BlockedBy { .. }
            | SupervisorError::UserManager { .. }
            | SupervisorError::Exited { command: _, status: _, said: _ }
            | SupervisorError::Signalled { .. }
            | SupervisorError::Exchange { call: _, source: _ }
            | SupervisorError::Answered { call: _, status: _, body: _ }
            | SupervisorError::Stalled { call: _, within: _ } => Self::Unavailable,
            SupervisorError::Status { supervisor: _, label: _, exit: _, output: _ }
            | SupervisorError::Undecoded { call: _, source: _ }
            | SupervisorError::Undigested { host: _, command: _, source: _ } => Self::Protocol,
            SupervisorError::Request { call: Call::Command { .. } | Call::Receipt { .. }, .. }
            | SupervisorError::Journal { .. }
            | SupervisorError::PropertyList { .. }
            | SupervisorError::ProbeEncoding { .. } => Self::Software,
            SupervisorError::Connect { call: _, source } | SupervisorError::Unrun { command: _, source } | SupervisorError::Io(source) => source.kind().into(),
            SupervisorError::Ssh(source) => source.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn detail(text: &str) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match text {
        "" => Ok(()),
        rest => formatter.write_str(": ").and_then(|()| formatter.write_str(rest)),
    })
}

fn duration(within: &Duration) -> impl fmt::Display {
    const PRINTER: SpanPrinter = SpanPrinter::new();
    fmt::from_fn(move |formatter| PRINTER.print_unsigned_duration(within, StdFmtWrite(formatter)).map_err(|_| fmt::Error))
}
