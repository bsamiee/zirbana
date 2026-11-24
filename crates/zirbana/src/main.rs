//! The engine: one program holding every piece of logic, with a command line.

#![feature(error_reporter, exit_status_error, try_blocks)]

use std::error::Report;
use std::io::{self, ErrorKind, Write as _};
use std::process::ExitStatusError;

use clap::Parser;
use sysexits::ExitCode;

mod commands;

/// Makes real systems match a backend's definition, and keeps them matched.
#[derive(Debug, Parser)]
#[command(version)]
enum Command {
    /// Prints the document the definition in this directory produces
    Emit,
}

/// The definition in the directory a command runs in.
const DEFINITION: &str = "backend.ts";

/// What the engine was doing when the system refused it.
#[derive(Debug, derive_more::Display)]
enum Operation {
    #[display("read the definition")]
    Read,
    #[display("start {_0}")]
    Start(&'static str),
    #[display("print the document")]
    Print,
}

/// Each way a command of the engine fails, and through `sysexits::ExitCode` the status it exits with.
#[derive(Debug, thiserror::Error)]
enum EngineError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error("definition `{DEFINITION}` failed")]
    Failed(#[from] ExitStatusError),
    #[error("definition `{DEFINITION}` printed no document: it has no default export, or one JSON cannot hold")]
    Unprinted,
    #[error("the definition printed a document this engine refuses")]
    Refused(#[from] zirbana_types::DocumentError),
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        match value {
            EngineError::Io { operation: Operation::Read | Operation::Print, source } => source.into(),
            EngineError::Io { operation: Operation::Start(_), source: _ } => Self::Unavailable,
            EngineError::Failed(_) | EngineError::Unprinted => Self::Config,
            EngineError::Refused(_) => Self::DataErr,
        }
    }
}

/// A write whose reader closed its end before the write, as a write no one needed.
fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

fn main() -> ExitCode {
    let reported = |written, status| unread(written).map_or_else(ExitCode::from, |()| status);
    match Command::try_parse().map(|Command::Emit| commands::emit::run()) {
        Err(error) => reported(error.print(), if error.use_stderr() { ExitCode::Usage } else { ExitCode::Ok }),
        Ok(Ok(())) => ExitCode::Ok,
        Ok(Err(error)) => reported(writeln!(io::stderr(), "error: {}", Report::new(&error)), error.into()),
    }
}
