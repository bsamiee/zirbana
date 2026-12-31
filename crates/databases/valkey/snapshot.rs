use core::{error::Error, pin::Pin, time::Duration};
use std::io::{self, ErrorKind};

use jiff::Timestamp;
use redis::{RedisError, RedisResult, ServerErrorKind, Value, cmd, from_redis_value, parse_redis_value, parse_redis_value_async, pipe};
use secrecy::ExposeSecret;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, copy_buf};
use tokio::time;
use tokio_io_timeout::TimeoutReader;

use crate::connection::ByteStream;
use crate::{Endpoint, Login, ValkeyError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
enum Framing {
    Length(u64),
    Marker([u8; 40]),
}

impl Framing {
    async fn read(server: &mut (impl AsyncBufRead + Unpin)) -> RedisResult<Self> {
        let mut header = String::new();
        while server.read_line(&mut header).await? > 0 && header == "\n" {
            header.clear();
        }
        let framing = header.strip_prefix('$').and_then(|framing| framing.strip_suffix("\r\n"));
        match framing.map(|length| length.strip_prefix("EOF:").ok_or(length)) {
            Some(Ok(marker)) => marker.as_bytes().try_into().map(Self::Marker).map_err(invalid),
            Some(Err(length)) => length.parse().map(Self::Length).map_err(invalid),
            None => parse_redis_value(header.as_bytes()).and_then(Value::extract_error).and_then(|_| Err(invalid(header.as_str()))),
        }
    }

    async fn copy(self, server: &mut (impl AsyncBufRead + Unpin), output: &mut (impl AsyncWrite + Unpin)) -> io::Result<u64> {
        match self {
            Self::Length(length) => {
                let copied = copy_buf(&mut server.take(length), output).await?;
                (copied == length).then_some(copied).ok_or_else(|| ErrorKind::UnexpectedEof.into())
            }
            Self::Marker(marker) => {
                let (mut buffer, mut copied) = (Vec::<u8>::with_capacity(1 << 16), 0);
                loop {
                    (server.read_buf(&mut buffer).await? > 0).then_some(()).ok_or(ErrorKind::UnexpectedEof)?;
                    let end = buffer.windows(marker.len()).position(|bytes| bytes == marker);
                    let bytes = end.unwrap_or_else(|| buffer.len().saturating_sub(marker.len() - 1));
                    output.write_all(buffer.drain(..bytes).as_slice()).await?;
                    copied += bytes as u64;
                    if end.is_some() {
                        break Ok(copied);
                    }
                }
            }
        }
    }
}

#[derive(derive_more::Debug)]
pub struct Snapshot {
    pub captured: Timestamp,
    framing: Framing,
    #[debug(skip)]
    server: BufReader<Pin<Box<dyn ByteStream>>>,
}

impl Snapshot {
    pub async fn take(endpoint: &Endpoint, login: Login<'_>, timeout: Duration) -> Result<Self, ValkeyError> {
        let opened = time::timeout(timeout, endpoint.open()).await.unwrap_or_else(|elapsed| Err(endpoint.unreachable(elapsed.into())))?;
        Self::over(opened, login, Some(timeout)).await
    }

    pub async fn over(stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static, login: Login<'_>, response_timeout: Option<Duration>) -> Result<Self, ValkeyError> {
        let mut stream = TimeoutReader::new(stream);
        stream.set_timeout(response_timeout);
        let mut server = BufReader::new(Box::pin(stream) as Pin<Box<dyn ByteStream>>);
        let options = ("capa", "eof", "rdb-only", 1, "version", "255.255.255");
        let greeting = pipe().cmd("AUTH").arg((login.user, login.password.expose_secret())).cmd("TIME").cmd("REPLCONF").arg(options).get_packed_pipeline();
        send(&mut server, &greeting).await?;
        let mut decoder = None;
        let mut reply = async || parse_redis_value_async(decoder.get_or_insert_default(), &mut server).await.and_then(Value::extract_error);
        reply().await.map_err(ValkeyError::sign_in(login))?;
        let clock = async {
            let (seconds, microseconds) = from_redis_value::<(i64, i32)>(reply().await?)?;
            Timestamp::new(seconds, microseconds.saturating_mul(1_000)).map_err(invalid)
        };
        let captured = clock.await.map_err(ValkeyError::command("TIME"))?;
        match reply().await {
            Err(refusal) if refusal.kind() == redis::ErrorKind::Server(ServerErrorKind::ResponseError) => Ok(()),
            accepted => accepted.map(drop),
        }
        .map_err(ValkeyError::command("REPLCONF"))?;
        send(&mut server, &cmd("SYNC").get_packed_command()).await?;
        let framing = Framing::read(&mut server).await.map_err(ValkeyError::command("SYNC"))?;
        Ok(Self { captured, framing, server })
    }

    pub async fn write(self, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, ValkeyError> {
        let Self { framing, mut server, .. } = self;
        let copying = async {
            let copied = framing.copy(&mut server, output).await?;
            output.flush().await.map(|()| copied)
        };
        copying.await.map_err(|source| ValkeyError::Snapshot { source })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn send(server: &mut (impl AsyncWrite + Unpin), request: &[u8]) -> Result<(), ValkeyError> {
    let sending = async {
        server.write_all(request).await?;
        server.flush().await
    };
    sending.await.map_err(|source| ValkeyError::Snapshot { source })
}

fn invalid(source: impl Into<Box<dyn Error + Send + Sync>>) -> RedisError { io::Error::new(ErrorKind::InvalidData, source).into() }
