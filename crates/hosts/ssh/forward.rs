use core::net::SocketAddr;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::{Connection, SshError, Unforwarded};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn forwarded(connection: &Connection, port: u32, local: SocketAddr) -> Result<u32, SshError> {
    let refused = |reason| SshError::Forward { host: connection.host().to_owned(), port, reason };
    let held = connection.forwards.lock().get(&port) == Some(&local);
    if held {
        Ok(port)
    } else {
        match (connection.handle.tcpip_forward("127.0.0.1", port).await, port) {
            (Ok(bound), 0) | (Ok(_), bound) => {
                connection.forwards.lock().insert(bound, local);
                Ok(bound)
            }
            (Err(russh::Error::RequestDenied), 1..) => match connection.handle.channel_open_direct_tcpip("127.0.0.1", port, "127.0.0.1", 0).await {
                Ok(probe) => {
                    probe.close().await?;
                    Err(refused(Unforwarded::Held))
                }
                Err(russh::Error::ChannelOpenFailure(_)) => Err(refused(Unforwarded::Disallowed)),
                Err(error) => Err(error.into()),
            },
            (Err(russh::Error::RequestDenied), 0) => Err(refused(Unforwarded::Disallowed)),
            (Err(error), _) => Err(error.into()),
        }
    }
}

pub async fn direct(connection: &Connection, address: SocketAddr) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, SshError> {
    match connection.handle.channel_open_direct_tcpip(address.ip().to_string(), address.port().into(), "127.0.0.1", 0).await {
        Ok(channel) => Ok(channel.into_stream()),
        Err(russh::Error::ChannelOpenFailure(_)) => Err(SshError::ChannelOpen { host: connection.host().to_owned(), address }),
        Err(error) => Err(error.into()),
    }
}
