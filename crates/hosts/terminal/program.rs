use core::time::Duration;
use std::error::Report;
use std::io::{self, ErrorKind, Write};
use std::process::{self, Termination};

use clap::Parser;
use clap::error::{ContextKind, ContextValue};
use sysexits::ExitCode;
use tokio::runtime::Builder;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{LevelFilter, ParseError};

use crate::raw_mode::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Failure: core::error::Error {
    fn exit_code(&self) -> ExitCode;

    fn next_command(&self) -> Option<String> { None }
}

impl Failure for TerminalError {
    fn exit_code(&self) -> ExitCode { self.source.kind().into() }
}

#[derive(Debug, Clone, Copy)]
pub enum Runtime {
    Current,
    Pool { shutdown: Duration },
}

impl Runtime {
    pub fn block_on<T>(self, work: impl Future<Output = T>) -> io::Result<T> {
        let (mut builder, shutdown) = match self {
            Self::Current => (Builder::new_current_thread(), Duration::ZERO),
            Self::Pool { shutdown } => (Builder::new_multi_thread(), shutdown),
        };
        let runtime = builder.enable_all().build()?;
        let ended = runtime.block_on(work);
        runtime.shutdown_timeout(shutdown);
        Ok(ended)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn run<Arguments: Parser, Success: Termination, Error: Failure>(operation: impl FnOnce(Arguments) -> Result<Success, Error>) -> process::ExitCode {
    match Arguments::try_parse() {
        Ok(arguments) => operation(arguments).map_or_else(|error| report(&error), Termination::report),
        Err(mut usage) if usage.use_stderr() => {
            if usage.kind() == clap::error::ErrorKind::ValueValidation {
                usage.insert(ContextKind::InvalidValue, ContextValue::String("…".to_owned()));
            }
            drop(usage.print());
            ExitCode::Usage.report()
        }
        Err(help) => ignore_broken_pipe(help.print()).map_err(during("write standard output")).map_or_else(|error| report(&error), |()| process::ExitCode::SUCCESS),
    }
}

fn report(failure: &impl Failure) -> process::ExitCode {
    let next = failure.next_command().map_or_else(String::new, |command| format!("next: {command}\n"));
    drop(io::stderr().write_all(format!("error: {}\n{next}", Report::new(failure)).as_bytes()));
    failure.exit_code().report()
}

pub fn log(level: LevelFilter, directives: Option<&str>) -> Result<(), ParseError> {
    let filter = EnvFilter::builder().with_default_directive(level.into()).parse(directives.unwrap_or_default())?;
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).with_ansi(false).log_internal_errors(false).init();
    Ok(())
}

pub fn ignore_broken_pipe(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }
