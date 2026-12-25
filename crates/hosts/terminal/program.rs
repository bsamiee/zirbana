use core::fmt;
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

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Failure: core::error::Error {
    fn exit_code(&self) -> ExitCode;

    fn next_command(&self) -> Option<String> { None }
}

#[derive(Debug, Clone, Copy)]
pub enum Runtime {
    Current,
    Pool { shutdown: Duration },
}

impl Runtime {
    pub fn block_on<T>(self, work: impl Future<Output = T>) -> io::Result<T> {
        let runtime = match self {
            Self::Current => Builder::new_current_thread(),
            Self::Pool { .. } => Builder::new_multi_thread(),
        }
        .enable_all()
        .build()?;
        let ended = runtime.block_on(work);
        match self {
            Self::Current => runtime.shutdown_background(),
            Self::Pool { shutdown } => runtime.shutdown_timeout(shutdown),
        }
        Ok(ended)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn run<Arguments: Parser, Success: Termination, Error: Failure>(operation: impl FnOnce(Arguments) -> Result<Success, Error>) -> process::ExitCode {
    match Arguments::try_parse().map(operation) {
        Ok(Ok(success)) => success.report(),
        Ok(Err(error)) => {
            let next = fmt::from_fn(|out| error.next_command().map_or(Ok(()), |command| write!(out, "\nnext: {command}")));
            writeln!(io::stderr(), "error: {}{next}", Report::new(&error)).map_or_else(ExitCode::from, |()| error.exit_code()).report()
        }
        Err(mut usage) if usage.use_stderr() => {
            if usage.kind() == clap::error::ErrorKind::ValueValidation {
                usage.insert(ContextKind::InvalidValue, ContextValue::String("…".to_owned()));
            }
            usage.print().map_or_else(ExitCode::from, |()| ExitCode::Usage).report()
        }
        Err(help) => ignore_broken_pipe(help.print()).map_or_else(ExitCode::from, |()| ExitCode::Ok).report(),
    }
}

pub fn log(level: LevelFilter, directives: Option<&str>) -> Result<(), ParseError> {
    let filter = EnvFilter::builder().with_default_directive(level.into()).parse(directives.unwrap_or_default())?;
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).with_ansi(false).init();
    Ok(())
}

pub fn ignore_broken_pipe(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }
