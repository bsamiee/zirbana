use core::fmt::Display;
use std::io::{self, Write};

use serde::Serialize;
use zirbana_deployment::requests::Reply;
use zirbana_deployment::{DeploymentError, Operation};
use zirbana_terminal::program::ignore_broken_pipe;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Output {
    Json,
    Text,
}

impl Reply for Output {
    fn send(&mut self, value: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        match self {
            Self::Json => print(&[serde_json::to_vec(value)?.as_slice(), b"\n"].concat()),
            Self::Text => print(value.to_string().as_bytes()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn print(bytes: &[u8]) -> Result<(), DeploymentError> {
    let mut out = io::stdout().lock();
    ignore_broken_pipe(out.write_all(bytes).and_then(|()| out.flush())).map_err(|source| DeploymentError::Io { operation: Operation::Print, source })
}
