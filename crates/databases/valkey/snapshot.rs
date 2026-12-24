use std::io::{self, ErrorKind};

use redis::{Cmd, cmd, parse_redis_value};
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, copy};

use crate::connection::{ADMINISTRATOR, ValkeyError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn copy_dataset(server: impl AsyncRead + AsyncWrite + Unpin, password: &SecretString, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
    let mut server = BufReader::new(server);
    answer(&mut server, "AUTH", cmd("AUTH").arg((ADMINISTRATOR, password.expose_secret()))).await?;
    answer(&mut server, "REPLCONF", cmd("REPLCONF").arg(("capa", "eof", "rdb-only", 1))).await?;
    let announced = answer(&mut server, "SYNC", &cmd("SYNC")).await?;
    let copying = async {
        let copied = match announced.trim_end().strip_prefix('$').map(|length| (length.strip_prefix("EOF:"), length.parse())) {
            Some((Some(mark), _)) => until_mark(&mut server, mark.as_bytes(), output).await,
            Some((None, Ok(length))) => copy(&mut (&mut server).take(length), output).await.and_then(|copied| (copied == length).then_some(copied).ok_or_else(|| ErrorKind::UnexpectedEof.into())),
            _ => Err(ErrorKind::InvalidData.into()),
        };
        output.flush().await.and(copied)
    };
    copying.await.map_err(|source| ValkeyError::Snapshot { source })
}

async fn answer(server: &mut (impl AsyncBufRead + AsyncWrite + Unpin), name: &'static str, command: &Cmd) -> Result<String, ValkeyError> {
    let failed = |source| ValkeyError::Snapshot { source };
    server.write_all(&command.get_packed_command()).await.map_err(failed)?;
    let mut line = String::new();
    while line.trim_end().is_empty() {
        line.clear();
        (server.read_line(&mut line).await.map_err(failed)? > 0).then_some(()).ok_or_else(|| failed(ErrorKind::UnexpectedEof.into()))?;
    }
    let refused = line.starts_with('-').then(|| parse_redis_value(line.as_bytes()).and_then(redis::Value::extract_error));
    refused.transpose().map_err(ValkeyError::command(ADMINISTRATOR, name)).map(|_| line)
}

async fn until_mark(server: &mut (impl AsyncRead + Unpin), mark: &[u8], output: &mut (impl AsyncWrite + Unpin)) -> io::Result<u64> {
    let (mut held, mut copied) = (Vec::with_capacity(1 << 16), 0);
    while server.read_buf(&mut held).await? > 0 {
        let ready = held.len().saturating_sub(mark.len());
        output.write_all(held.get(..ready).unwrap_or_default()).await?;
        held.drain(..ready);
        copied += ready as u64;
    }
    (held == mark).then_some(copied).ok_or_else(|| ErrorKind::UnexpectedEof.into())
}
