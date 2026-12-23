use core::fmt::Display;
use std::io::{self, Write};

use serde::Serialize;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::ignore_broken_pipe;

use crate::errors::{CliError, Operation};

pub(crate) fn show(value: &(impl Serialize + Display), structured: bool) -> Result<(), CliError> {
    if structured { json(value, false) } else { output(value) }
}

pub(crate) fn show_partial(value: &(impl Serialize + Display), structured: bool, partial: bool, subject: &'static str) -> Result<(), CliError> {
    CliError::multiple(show(value, structured).err().into_iter().chain(partial.then_some(CliError::Partial(subject))))
}

pub(crate) fn json(value: &impl Serialize, pretty: bool) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    let encoded = if pretty { serde_json::to_writer_pretty(&mut out, value) } else { serde_json::to_writer(&mut out, value) };
    let written = match encoded {
        Ok(()) => out.write_all(b"\n").and_then(|()| out.flush()),
        Err(error) if error.is_io() => Err(io::Error::from(error)),
        Err(error) => return Err(DeploymentError::Encode(error).into()),
    };
    ignore_broken_pipe(written).map_err(|source| Operation::Report.failure(source))
}

pub(crate) fn document(bytes: &[u8]) -> Result<(), CliError> { stdout(Operation::PrintDocument, |out| out.write_all(bytes)) }

pub(crate) fn output(text: impl Display) -> Result<(), CliError> { stdout(Operation::Report, |out| write!(out, "{text}")) }

fn stdout(operation: Operation, write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    ignore_broken_pipe(write(&mut out).and_then(|()| out.flush())).map_err(|source| operation.failure(source))
}
