//! The engine: one program holding every piece of logic, with a command line.

#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, Write as _};
use std::process::{ExitCode, ExitStatus};

use clap::{Parser, Subcommand};
use zirbana_catalog as _;
use zirbana_codegen as _;
use zirbana_drivers as _;
use zirbana_executor as _;
use zirbana_planner as _;
use zirbana_providers as _;
use zirbana_resolver as _;
use zirbana_store as _;

mod check;
mod commands;
mod lifetimes;
mod mcp;
mod session;

/// Makes real systems match a backend's definition, and keeps them matched.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Prints the document the definition in this directory produces
    Emit,
}

/// What the engine was doing when the system refused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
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
    #[error("the definition printed a document this engine refuses")]
    Refused { source: serde_path_to_error::Error<serde_json::Error> },
}

impl From<EngineError> for sysexits::ExitCode {
    fn from(value: EngineError) -> Self {
        match value {
            EngineError::Io { operation: Operation::Read, source: _ } => Self::NoInput,
            EngineError::Io { operation: Operation::Start, source: _ } => Self::Unavailable,
            EngineError::Io { operation: Operation::Print, source } => source.into(),
            EngineError::Failed { status: _ } => Self::Config,
            EngineError::Refused { source: _ } => Self::DataErr,
        }
    }
}

fn main() -> ExitCode {
    Args::try_parse()
        .map_or_else(
            |error| error.print().map_or_else(sysexits::ExitCode::from, |()| if error.use_stderr() { sysexits::ExitCode::Usage } else { sysexits::ExitCode::Ok }),
            |Args { command }| {
                match command {
                    Command::Emit => commands::emit::run(),
                }
                .map_or_else(|error| writeln!(io::stderr(), "error: {}", Report::new(&error)).map_or_else(sysexits::ExitCode::from, |()| error.into()), |()| sysexits::ExitCode::Ok)
            },
        )
        .into()
}
