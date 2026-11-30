use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::env::JoinPathsError;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::ExitStatus;

use http::StatusCode;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use zirbana_planner::PlannerError;

// --- [MODELS] --------------------------------------------------------------------------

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
    #[display("the stop of launchd job `{job}`")]
    Stop { job: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error(transparent)]
    Docker(#[from] zirbana_docker::DockerError),
    #[error(transparent)]
    Image(#[from] zirbana_image::ImageError),
    #[error("daemon `{name}` passed no probe within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Missed { name: String, within: Duration, source: Box<Self> },
    #[error("`{command}` could not run")]
    Unrun { command: String, source: io::Error },
    #[error(fmt = exited)]
    Exited { at: At, command: String, status: i64, said: String },
    #[error("`{command}` {at} ended by the signal {signal}")]
    Signalled { at: At, command: String, signal: String },
    #[error("`{command}` {at} printed no SHA-256 digest")]
    Undigested { at: At, command: String, source: hex::FromHexError },
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Shares(#[from] zirbana_shares::SharesError),
    #[error("{call} accepts no connection")]
    Connect { call: Call, source: io::Error },
    #[error("{call} is a request HTTP cannot state")]
    Request { call: Call, source: http::Error },
    #[error(fmt = answered)]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} gave no answer within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Stalled { call: Call, within: Duration },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("`{}` holds a modification time no timestamp holds", file.display())]
    Modified { file: PathBuf, source: jiff::Error },
    #[error("the engine's folder holds `:`, which `PATH` cannot")]
    Path(#[from] JoinPathsError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Plan(Box<PlannerError>),
}

impl DriverError {
    pub(crate) fn ended(command: String, status: ExitStatus, said: &[u8]) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Exited { at: At::Here, command, status: i64::from(code), said: String::from_utf8_lossy(said).into_owned() },
            (None, signal) => Self::Signalled { at: At::Here, command, signal: signal.map_or_else(|| status.to_string(), |number| number.to_string()) },
        }
    }
}

impl From<bollard::errors::Error> for DriverError {
    fn from(value: bollard::errors::Error) -> Self { Self::Docker(value.into()) }
}

impl From<PlannerError> for DriverError {
    fn from(value: PlannerError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<DriverError> for NEVec<DriverError> {
    fn from(value: DriverError) -> Self { Self::new(value) }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn answered(call: &Call, status: &StatusCode, body: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    if body.is_empty() { write!(formatter, "{call} answered {status}") } else { write!(formatter, "{call} answered {status}: {body}") }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "`thiserror` hands each field of a variant to its `fmt` function by reference")]
fn exited(at: &At, command: &str, status: &i64, said: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    if said.is_empty() { write!(formatter, "`{command}` {at} exited {status}") } else { write!(formatter, "`{command}` {at} exited {status}: {said}") }
}
