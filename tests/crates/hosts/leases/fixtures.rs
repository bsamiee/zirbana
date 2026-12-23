use core::time::Duration;
use std::io::{self, ErrorKind};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use zirbana_leases::LeaseError;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const TICK: Duration = Duration::from_millis(1);
pub(super) const DEADLINE: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(super) enum Failure {
    #[error(transparent)]
    Session(#[from] LeaseError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
    #[error(transparent)]
    Deadline(#[from] tokio::time::error::Elapsed),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn response(peer: &mut BufReader<DuplexStream>) -> Result<Value, Failure> {
    let mut line = String::new();
    let length = peer.read_line(&mut line).await?;
    (length > 0 && line.ends_with('\n')).then_some(()).ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, "expected a newline-terminated response"))?;
    Ok(line.parse()?)
}

pub(super) async fn send(peer: &mut BufReader<DuplexStream>, request: &Value) -> io::Result<()> { peer.get_mut().write_all(format!("{request}\n").as_bytes()).await }
