use core::fmt;
use core::num::NonZero;
use core::time::Duration;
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
use zirbana_document::{Os, Refusal, Supervisor};
use zirbana_ssh::{Connection, SshError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Endpoint<'machine> {
    Here(Os),
    Machine(&'machine Connection),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("port {port}")]
    Probe { port: NonZero<u16> },
    #[display("`{command}`")]
    Command { command: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("daemon `{name}` passed no probe within {}", duration(.within))]
    Missed { name: String, within: Duration, source: Box<Self> },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error("`{command}` exited {status}{}", detail(.said))]
    Exited { command: String, status: i32, said: String },
    #[error("`{command}` ended by the signal {signal}")]
    Signalled { command: String, signal: String },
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
        match status.code() {
            Some(status) => Self::Exited { command, status, said: String::from_utf8_lossy(said).into_owned() },
            None => Self::Signalled { command, signal: status.signal().as_ref().map_or_else(|| status.to_string(), ToString::to_string) },
        }
    }
}

impl From<SupervisorError> for NEVec<SupervisorError> {
    fn from(value: SupervisorError) -> Self { Self::new(value) }
}

impl From<&SupervisorError> for ExitCode {
    fn from(value: &SupervisorError) -> Self {
        match value {
            SupervisorError::NonUtf8Path { path: _ } | SupervisorError::Broken { value: _ } | SupervisorError::Refused(_) | SupervisorError::Request { call: Call::Probe { port: _ }, source: _ } =>
                Self::DataErr,
            SupervisorError::Missed { name: _, within: _, source: _ }
            | SupervisorError::Exited { command: _, status: _, said: _ }
            | SupervisorError::Signalled { command: _, signal: _ }
            | SupervisorError::Exchange { call: _, source: _ }
            | SupervisorError::Answered { call: _, status: _, body: _ }
            | SupervisorError::Stalled { call: _, within: _ } => Self::Unavailable,
            SupervisorError::Status { supervisor: _, label: _, exit: _, output: _ }
            | SupervisorError::Undecoded { call: _, source: _ }
            | SupervisorError::Undigested { host: _, command: _, source: _ } => Self::Protocol,
            SupervisorError::Request { call: Call::Command { command: _ }, source: _ } => Self::Software,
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

// --- [COMPOSITION] ---------------------------------------------------------------------

mod control;
mod daemon;
mod launchd;
mod probe;
mod systemd;
mod timer;
mod trim;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use control::{changed, changes, contents, digested, found, observed, placed, read_status, timed};
pub use daemon::{Act, Change, File, Kind, Observed, Shown, State, Status, decode_status, disabled, filed, files, folder, labels, located, own, planned, prefixed, uploaded};
pub use probe::answered;
pub use systemd::recovery::reconcile;
pub use timer::{Install, housekeeping, install, installed, timer};
pub use trim::{Held, Trim, held, tidied, trimmed};
