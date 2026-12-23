use core::fmt::Display;
use std::io::{self, Write};

use serde::Serialize;
use zirbana_deployment::{DeploymentError, Operation};
use zirbana_terminal::program::ignore_broken_pipe;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn show(value: &(impl Serialize + Display), structured: bool) -> Result<(), DeploymentError> { if structured { json(value) } else { text(value) } }

pub(crate) fn report(value: &(impl Serialize + Display), structured: bool, failure: Option<DeploymentError>) -> Result<(), DeploymentError> {
    DeploymentError::all(show(value, structured).err().into_iter().chain(failure))
}

pub(crate) fn json(value: &impl Serialize) -> Result<(), DeploymentError> { print(&[serde_json::to_vec(value)?.as_slice(), b"\n"].concat()) }

pub(crate) fn text(value: impl Display) -> Result<(), DeploymentError> { print(value.to_string().as_bytes()) }

pub(crate) fn print(bytes: &[u8]) -> Result<(), DeploymentError> {
    let mut out = io::stdout().lock();
    ignore_broken_pipe(out.write_all(bytes).and_then(|()| out.flush())).map_err(|source| DeploymentError::Io { operation: Operation::Print, source })
}
