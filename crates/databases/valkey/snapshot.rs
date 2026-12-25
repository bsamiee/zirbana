use std::io::{self, ErrorKind};

use redis::{RedisResult, Value, cmd, parse_redis_value, pipe};
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::server::{ADMINISTRATOR, ValkeyError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn copy_dataset(server: impl AsyncRead + AsyncWrite + Unpin, password: &SecretString, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
    let mut server = BufReader::new(server);
    let refused = |command| ValkeyError::command(ADMINISTRATOR, command);
    let mut opening = pipe();
    opening.cmd("AUTH").arg((ADMINISTRATOR, password.expose_secret())).cmd("REPLCONF").arg(("capa", "eof", "rdb-only", 1, "version", "255.255.255"));
    answer(&mut server, &opening.get_packed_pipeline()).await.map_err(refused("AUTH"))?;
    match answer(&mut server, &[]).await {
        Err(source) if source.detail() != Some("Unrecognized REPLCONF option: version") => Err(refused("REPLCONF")(source)),
        Ok(_) | Err(_) => Ok(()),
    }?;
    let announced = answer(&mut server, &cmd("SYNC").get_packed_command()).await.map_err(refused("SYNC"))?;
    let copying = async {
        let (mark, length) = match announced.strip_prefix("$EOF:") {
            Some(mark) => (mark, None),
            None => ("", Some(announced.trim_start_matches('$').parse::<u64>().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?)),
        };
        let mut dataset = server.take(length.unwrap_or(u64::MAX));
        let (mut held, mut copied) = (Vec::with_capacity(1 << 16), 0);
        while dataset.read_buf(&mut held).await? > 0 {
            let ready = held.len().saturating_sub(mark.len());
            output.write_all(held.drain(..ready).as_slice()).await?;
            copied += ready as u64;
        }
        output.flush().await?;
        (held == mark.as_bytes() && length.is_none_or(|length| length == copied)).then_some(copied).ok_or_else(|| io::Error::from(ErrorKind::UnexpectedEof))
    };
    copying.await.map_err(|source| ValkeyError::Snapshot { source })
}

async fn answer(server: &mut (impl AsyncBufRead + AsyncWrite + Unpin), request: &[u8]) -> RedisResult<String> {
    server.write_all(request).await?;
    server.flush().await?;
    let mut line = String::new();
    while server.read_line(&mut line).await? > 0 && line == "\n" {
        line.clear();
    }
    match parse_redis_value(line.as_bytes()).and_then(Value::extract_error) {
        Err(refusal) if !line.starts_with('$') => Err(refusal),
        Ok(_) | Err(_) => Ok(line.trim_end().to_owned()),
    }
}
