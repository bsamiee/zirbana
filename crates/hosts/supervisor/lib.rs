#![feature(deref_patterns)]

use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::ExitStatus;

use http::StatusCode;
use itertools::Itertools as _;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use zirbana_document::{Refusal, Supervisor};
use zirbana_ssh::Connection;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Endpoint<'machine> {
    Here(zirbana_document::Os),
    Machine(&'machine Connection),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum At {
    #[display("here")]
    Here,
    #[display("on `{_0}`")]
    Host(String),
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
    #[error("daemon `{name}` passed no probe within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Missed { name: String, within: Duration, source: Box<Self> },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error("`{command}` exited {status}{}", fmt::from_fn(|line| if said.is_empty() { Ok(()) } else { write!(line, ": {said}") }))]
    Exited { command: String, status: i32, said: String },
    #[error("`{command}` ended by the signal {signal}")]
    Signalled { command: String, signal: String },
    #[error("`{command}` {at} printed no SHA-256 digest")]
    Undigested { at: At, command: String, source: hex::FromHexError },
    #[error("{supervisor} answered exit {exit} and no status of job `{label}`: {output}")]
    Status { supervisor: Supervisor, label: String, exit: u32, output: String },
    #[error("{call} accepts no connection")]
    Connect { call: Call, source: io::Error },
    #[error("{call} is a request HTTP cannot state")]
    Request { call: Call, source: http::Error },
    #[error("{call} broke off before its answer ended")]
    Exchange { call: Call, source: hyper::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} gave no answer within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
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
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl SupervisorError {
    pub(crate) fn ended(command: String, status: ExitStatus, said: &[u8]) -> Self {
        match (status.code(), status.signal()) {
            (Some(status), _) => Self::Exited { command, status, said: String::from_utf8_lossy(said).into_owned() },
            (None, signal) => Self::Signalled { command, signal: signal.map_or_else(|| status.to_string(), |number| number.to_string()) },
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
            | SupervisorError::Undigested { at: _, command: _, source: _ } => Self::Protocol,
            SupervisorError::Request { call: Call::Command { command: _ }, source: _ } => Self::Software,
            SupervisorError::Connect { call: _, source } | SupervisorError::Unrun { command: _, source } | SupervisorError::Io(source) => source.kind().into(),
            SupervisorError::Ssh(source) => source.into(),
        }
    }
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
pub use timer::{Install, housekeeping, install, installed, timer};
pub use trim::{Held, Trim, held, tidied, trimmed};
