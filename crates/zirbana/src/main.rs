//! The engine: one program holding every piece of logic, with a command line.

#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, Write as _};
use std::process::ExitStatus;

use clap::Parser;
use commands::emit::DEFINITION;
use sysexits::ExitCode;

mod check;
mod commands;
mod lifetimes;
mod mcp;
mod session;

/// Makes real systems match a backend's definition, and keeps them matched.
#[derive(Debug, Parser)]
#[command(version)]
enum Command {
    /// Prints the document the definition in this directory produces
    Emit,
}

/// What the engine was doing when the system refused it.
#[derive(Debug, derive_more::Display)]
enum Operation {
    #[display("read the definition")]
    Read,
    #[display("start node")]
    Start,
    #[display("print the document")]
    Print,
}

/// Each way a command of the engine fails, and through `sysexits::ExitCode` the status it exits with.
#[derive(Debug, thiserror::Error)]
enum EngineError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error("the definition failed with {status}")]
    Failed { status: ExitStatus },
    #[error("the definition printed no document: {DEFINITION} has no default export, or one JSON cannot hold")]
    Unprinted,
    #[error("the definition printed a document this engine refuses")]
    Refused { source: serde_path_to_error::Error<serde_json::Error> },
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        match value {
            EngineError::Io { operation: Operation::Read | Operation::Print, source } => source.into(),
            EngineError::Io { operation: Operation::Start, source: _ } => Self::Unavailable,
            EngineError::Failed { status: _ } | EngineError::Unprinted => Self::Config,
            EngineError::Refused { source: _ } => Self::DataErr,
        }
    }
}

fn main() -> ExitCode {
    Command::try_parse().map_or_else(
        |error| error.print().map_or_else(ExitCode::from, |()| if error.use_stderr() { ExitCode::Usage } else { ExitCode::Ok }),
        |Command::Emit| commands::emit::run().map_or_else(|error| writeln!(io::stderr(), "error: {}", Report::new(&error)).map_or_else(ExitCode::from, |()| error.into()), |()| ExitCode::Ok),
    )
}
