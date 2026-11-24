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
    /// The process that removes a test run's fixtures once its last connection closes, and the hold a test process keeps on it
    #[command(subcommand)]
    Session(commands::session::Session),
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
    Refused(#[from] zirbana_document::DocumentError),
    #[error(transparent)]
    Session(#[from] commands::session::SessionError),
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        match value {
            EngineError::Io { operation: Operation::Read | Operation::Print, source } => source.into(),
            EngineError::Io { operation: Operation::Start(_), source: _ } => Self::Unavailable,
            EngineError::Failed(_) | EngineError::Unprinted => Self::Config,
            EngineError::Refused(_) => Self::DataErr,
            EngineError::Session(error) => error.into(),
        }
    }
}

/// A write to stdout whose reader closed its end before the write, as a write no one needed.
fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

fn main() -> ExitCode {
    match Command::try_parse().map(|command| match command {
        Command::Emit => commands::emit::run(),
        Command::Session(commands::session::Session::Serve(home)) => Ok(commands::session::serve(home)?),
        Command::Session(commands::session::Session::Attach(home)) => Ok(commands::session::attach(home)?),
    }) {
        Err(error) if error.use_stderr() => error.print().map(|()| ExitCode::Usage),
        Err(error) => unread(error.print()).map(|()| ExitCode::Ok),
        Ok(Ok(())) => Ok(ExitCode::Ok),
        Ok(Err(error)) => writeln!(io::stderr(), "error: {}", Report::new(&error)).map(|()| error.into()),
    }
    .unwrap_or_else(ExitCode::from)
}
