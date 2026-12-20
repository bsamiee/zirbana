use core::fmt::Display;
use std::io::{self, Write};

use serde::Serialize;
use zirbana_deployment::error::DeploymentError;
use zirbana_deployment::host::ignore_broken_pipe;

use crate::error::{CliError, Operation};

pub(crate) fn show(value: &(impl Serialize + Display), json: bool) -> Result<(), CliError> {
    write(value, json, value)
}

pub(crate) fn write(value: &impl Serialize, json: bool, human: impl Display) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    let written = match json {
        true => match serde_json::to_writer(&mut out, value) {
            Ok(()) => out.write_all(b"\n"),
            Err(error) if error.is_io() => Err(error.into()),
            Err(error) => return Err(DeploymentError::Encode(error).into()),
        },
        false => write!(out, "{human}"),
    };
    finish(&mut out, written, Operation::Report)
}

pub(crate) fn document(bytes: &[u8]) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    let written = out.write_all(bytes);
    finish(&mut out, written, Operation::PrintDocument)
}

pub(crate) fn output(text: impl Display) -> Result<(), CliError> {
    let mut out = io::stdout().lock();
    let written = write!(out, "{text}");
    finish(&mut out, written, Operation::Report)
}

fn finish(out: &mut io::StdoutLock<'_>, written: io::Result<()>, operation: Operation) -> Result<(), CliError> {
    ignore_broken_pipe(written.and_then(|()| out.flush())).map_err(|source| CliError::Io { operation, source })
}
