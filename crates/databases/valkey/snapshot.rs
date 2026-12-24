use std::io::{self, ErrorKind};

use redis::{RedisError, cmd, parse_redis_value};
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, copy};

use crate::connection::ADMINISTRATOR;
use crate::errors::{ValkeyError, command_error};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn copy_dataset(server: impl AsyncRead + AsyncWrite + Unpin, password: &SecretString, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
    let failed = |source| ValkeyError::Snapshot { source };
    let mut server = BufReader::new(server);
    for (name, command) in [("AUTH", cmd("AUTH").arg((ADMINISTRATOR, password.expose_secret()))), ("REPLCONF", cmd("REPLCONF").arg(("capa", "eof", "rdb-only", 1)))] {
        server.write_all(&command.get_packed_command()).await.map_err(failed)?;
        accepted(&header(&mut server).await.map_err(failed)?).map_err(command_error(ADMINISTRATOR, name))?;
    }
    server.write_all(&cmd("SYNC").get_packed_command()).await.map_err(failed)?;
    let announced = header(&mut server).await.map_err(failed)?;
    let copied = match announced.trim_end().strip_prefix('$').map(|length| (length.strip_prefix("EOF:"), length.parse::<u64>())) {
        Some((Some(mark), _)) => until_mark(&mut server, mark.as_bytes(), output).await,
        Some((None, Ok(length))) => copy(&mut (&mut server).take(length), output).await.and_then(|copied| (copied == length).then_some(copied).ok_or_else(|| ErrorKind::UnexpectedEof.into())),
        _ => return Err(accepted(&announced).map_or_else(command_error(ADMINISTRATOR, "SYNC"), |()| failed(ErrorKind::InvalidData.into()))),
    };
    output.flush().await.map_err(failed)?;
    copied.map_err(failed)
}

async fn until_mark(server: &mut (impl AsyncRead + Unpin), mark: &[u8], output: &mut (impl AsyncWrite + Unpin)) -> io::Result<u64> {
    let mut held = Vec::with_capacity(1 << 16);
    let mut copied = 0;
    while server.read_buf(&mut held).await? > 0 {
        let ready = held.len().saturating_sub(mark.len());
        output.write_all(held.get(..ready).unwrap_or_default()).await?;
        held.drain(..ready);
        copied += ready as u64;
    }
    (held == mark).then_some(copied).ok_or_else(|| ErrorKind::UnexpectedEof.into())
}

async fn header(server: &mut (impl AsyncBufRead + Unpin)) -> io::Result<String> {
    let mut line = String::new();
    while line.trim_end().is_empty() {
        line.clear();
        if server.read_line(&mut line).await? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(line)
}

fn accepted(line: &str) -> Result<(), RedisError> { parse_redis_value(line.as_bytes())?.extract_error().map(drop) }
