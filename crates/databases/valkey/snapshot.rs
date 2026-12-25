use std::io::{self, ErrorKind};

use redis::{Cmd, RedisError, RedisResult, Value, cmd, parse_redis_value, parse_redis_value_async};
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::server::{ADMINISTRATOR, ValkeyError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn copy_dataset(server: impl AsyncRead + AsyncWrite + Unpin, password: &SecretString, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
    let mut server = BufReader::new(server);
    let refused = |command| ValkeyError::command(ADMINISTRATOR, command);
    answer(&mut server, cmd("AUTH").arg((ADMINISTRATOR, password.expose_secret()))).await.map_err(refused("AUTH"))?;
    answer(&mut server, cmd("REPLCONF").arg(("capa", "eof", "rdb-only", 1))).await.map_err(refused("REPLCONF"))?;
    match answer(&mut server, cmd("REPLCONF").arg(("version", "255.255.255"))).await {
        Err(source) if source.code() != Some("ERR") => Err(refused("REPLCONF")(source)),
        Ok(_) | Err(_) => Ok(()),
    }?;
    let announced = announcement(&mut server).await.map_err(refused("SYNC"))?;
    let copying = async {
        let (mark, length) = match announced.strip_prefix("EOF:") {
            Some(mark) => (mark, None),
            None => ("", Some(announced.parse::<u64>().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?)),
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

async fn answer(server: &mut (impl AsyncRead + AsyncWrite + Unpin), command: &Cmd) -> RedisResult<Value> {
    server.write_all(&command.get_packed_command()).await?;
    server.flush().await?;
    parse_redis_value_async(&mut <_ as Default>::default(), server).await?.extract_error()
}

async fn announcement(server: &mut (impl AsyncBufReadExt + AsyncWrite + Unpin)) -> RedisResult<String> {
    server.write_all(&cmd("SYNC").get_packed_command()).await?;
    server.flush().await?;
    while server.fill_buf().await?.starts_with(b"\n") {
        server.consume(1);
    }
    let mut line = String::new();
    server.read_line(&mut line).await?;
    line.trim_end().strip_prefix('$').map(str::to_owned).ok_or_else(|| {
        let refusal = parse_redis_value(line.as_bytes()).and_then(Value::extract_error);
        refusal.err().unwrap_or_else(|| RedisError::from(io::Error::from(ErrorKind::InvalidData)))
    })
}
