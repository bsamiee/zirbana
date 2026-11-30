#![feature(error_reporter)]

use std::io;
use std::path::PathBuf;

use sysexits::ExitCode;
use tokio::runtime::{Builder, Runtime};
use zirbana_deployment::DeploymentError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Operation {
    #[display("start a runtime")]
    Runtime,
    #[display("start a session of its own")]
    Detach,
    #[display("raise its limit of open files")]
    Files,
    #[display("listen on `{}`", _0.display())]
    Listen(PathBuf),
    #[display("accept a connection")]
    Accept,
    #[display("relay between the caller and the session process")]
    Relay,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error("another session process holds `{}`", lock.display())]
    Locked { lock: PathBuf },
    #[error("could not read the process table for process {pid}, its parent, and its start")]
    Process { pid: u32, source: Option<sysinfo::Error> },
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

impl From<SessionError> for ExitCode {
    fn from(value: SessionError) -> Self {
        match value {
            SessionError::Io { operation: _, source } => source.into(),
            SessionError::Locked { lock: _ } => Self::TempFail,
            SessionError::Process { pid: _, source: _ } => Self::OsErr,
            SessionError::Deployment(error) => error.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn runtime() -> Result<Runtime, SessionError> { Builder::new_current_thread().enable_all().build().map_err(|source| SessionError::Io { operation: Operation::Runtime, source }) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod attach;
mod labels;
mod serve;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use attach::attach;
pub use labels::{Counts, label};
pub use serve::serve;
