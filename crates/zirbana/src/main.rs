//! The engine: one program holding every piece of logic, with a command line.

#![feature(error_reporter, exit_status_error, try_blocks)]

use core::fmt;
use core::num::NonZero;
use std::error::Report;
use std::io::{self, ErrorKind, Write as _};
use std::path::PathBuf;
use std::process::ExitStatusError;

use clap::Parser;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use zirbana_drivers::docker::DriverError;
use zirbana_drivers::docker::colima::GuestError;
use zirbana_drivers::supervisor::JobError;
use zirbana_planner::docker::HeldError;

mod commands;

/// Makes real systems match a backend's definition, and keeps them matched.
#[derive(Debug, Parser)]
#[command(version)]
enum Command {
    /// Prints the document the definition in this directory produces
    Emit,
    /// Prints what an apply of `local` would change on this computer, and changes nothing
    Plan(commands::plan::Options),
    /// Makes `local` on this computer match the definition in this directory, printing its plan first
    Apply(commands::plan::Host),
    /// The process that removes a test run's fixtures once its last connection closes, and the hold a test process keeps on it
    #[command(subcommand)]
    Session(commands::session::Session),
    /// Sweeps this computer once: renews expiring containers by traffic, and removes what expired, what a dead session left, old probe helpers, and unnamed own copies
    Tend(commands::session::Home),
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
    #[display("print {_0}")]
    Print(&'static str),
    #[display("count this computer's processors")]
    Count,
    #[display("write a daemon's property list")]
    Render,
    #[display("lock `colima/start.lock` of the engine's folder")]
    Lock,
    #[display("run again under group `docker`")]
    Regroup,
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
    /// A refused document, with the file and line of the writer's source where the builder of the nearest record holding the refused field was called,
    /// where the definition's run wrote one.
    #[error("the definition printed a document this engine refuses{}", fmt::from_fn(|out| written.iter().try_for_each(|(file, line)| write!(out, ", written at {}:{line}", file.display()))))]
    Refused { source: zirbana_document::DocumentError, written: Option<(PathBuf, NonZero<u32>)> },
    #[error(transparent)]
    Session(#[from] commands::session::SessionError),
    #[error(transparent)]
    Tend(#[from] commands::tend::TendError),
    #[error("could not read this computer's memory")]
    Memory(#[source] Option<sysinfo::Error>),
    #[error("Colima printed a status of the engine's guest that the engine cannot read")]
    Status(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Guest(#[from] GuestError),
    #[error(transparent)]
    Docker(#[from] DriverError),
    #[error(transparent)]
    Job(#[from] JobError),
    #[error("{}", lines(_0))]
    Held(NEVec<HeldError>),
    #[error("{}", lines(_0))]
    Applied(NEVec<DriverError>),
    #[error("could not give an expiring container its deadline")]
    Deadline(#[from] jiff::Error),
    #[error("could not write a value as JSON")]
    Encode(#[from] serde_json::Error),
}

/// Each failure of a list on a line of its own.
fn lines<T>(failures: &NEVec<T>) -> String
where T: ToString {
    failures.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
}

impl From<EngineError> for ExitCode {
    fn from(value: EngineError) -> Self {
        // The status of a failure of Docker or of a container on it.
        let docker = |error: &DriverError| match error {
            DriverError::Outdated { message: _ }
            | DriverError::Registry { image: _, source: _ }
            | DriverError::Unready { name: _, reason: _ }
            | DriverError::Fetch(_)
            | DriverError::Ended { command: _, status: _ }
            | DriverError::Unreached { socket: _, source: _ }
            | DriverError::Stopped { socket: _ }
            | DriverError::Refused { socket: _, source: _ }
            | DriverError::Docker(_) => Self::Unavailable,
            DriverError::Moved { image: _, digest: _ } => Self::TempFail,
            DriverError::Unanswered { subject: _ } => Self::Protocol,
            DriverError::Record { file: _, source } | DriverError::Io(source) => source.kind().into(),
            DriverError::Renewal(_) => Self::DataErr,
            DriverError::Nameless { uid: _ } => Self::NoUser,
        };
        match value {
            EngineError::Io { operation: Operation::Read | Operation::Print(_) | Operation::Count | Operation::Lock | Operation::Regroup, source } => source.into(),
            EngineError::Io { operation: Operation::Start(_), source: _ } => Self::Unavailable,
            EngineError::Io { operation: Operation::Render, source: _ } | EngineError::Deadline(_) | EngineError::Encode(_) => Self::Software,
            EngineError::Failed(_) | EngineError::Unprinted => Self::Config,
            EngineError::Refused { source: _, written: _ } => Self::DataErr,
            EngineError::Session(error) => error.into(),
            EngineError::Tend(error) => error.into(),
            EngineError::Memory(_) => Self::OsErr,
            EngineError::Status(_) => Self::Protocol,
            EngineError::Guest(error) => match error {
                GuestError::Unpinned { program: _ } => Self::Software,
                GuestError::Path(_) => Self::Config,
                GuestError::Fetch(_) | GuestError::Ended { command: _, status: _ } => Self::Unavailable,
                GuestError::Docker(error) => docker(&error),
                GuestError::Io(source) => source.into(),
            },
            EngineError::Docker(error) => docker(&error),
            EngineError::Applied(errors) => docker(errors.first()),
            EngineError::Job(error) => match error {
                JobError::Run { command: _, source } | JobError::File(source) => source.into(),
                JobError::Failed { command: _, output: _ } => Self::Unavailable,
                JobError::Status(_) => Self::Protocol,
            },
            EngineError::Held(_) => Self::CantCreat,
        }
    }
}

/// A write to stdout whose reader closed its end before the write, as a write no one needed.
fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

/// Prints what a command gives on stdout, where a reader that closed its end needed none of it.
fn printed(what: &'static str, bytes: &[u8]) -> Result<(), EngineError> {
    let mut stdout = io::stdout().lock();
    unread(try {
        stdout.write_all(bytes)?;
        stdout.flush()?
    })
    .map_err(|source| EngineError::Io { operation: Operation::Print(what), source })
}

fn main() -> ExitCode {
    match Command::try_parse().map(|command| match command {
        Command::Emit => commands::emit::run(),
        Command::Plan(options) => commands::plan::run(options),
        Command::Apply(host) => commands::apply::run(&host),
        Command::Session(commands::session::Session::Serve(home)) => Ok(commands::session::serve(home)?),
        Command::Session(commands::session::Session::Attach(home)) => Ok(commands::session::attach(home)?),
        Command::Tend(home) => Ok(commands::tend::tend(home)?),
    }) {
        Err(error) if error.use_stderr() => error.print().map(|()| ExitCode::Usage),
        Err(error) => unread(error.print()).map(|()| ExitCode::Ok),
        Ok(Ok(())) => Ok(ExitCode::Ok),
        Ok(Err(error)) => writeln!(io::stderr(), "error: {}", Report::new(&error)).map(|()| error.into()),
    }
    .unwrap_or_else(ExitCode::from)
}
