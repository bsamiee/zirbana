use core::net::SocketAddr;
use core::num::NonZero;
use std::io;

use tokio::net::TcpListener;
use tokio_util::task::TaskTracker;

use super::{Forward, Listener, Target, relay, report};
use crate::client::Client;
use crate::errors::SshError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn forward_local(&self, bind: SocketAddr, target: Target) -> Result<Forward, SshError> {
        (!self.is_closed()).then_some(()).ok_or_else(|| self.failure("open a local forward", russh::Error::Disconnect))?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: bind, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let port = NonZero::new(address.port()).ok_or_else(|| listening(io::ErrorKind::AddrNotAvailable.into()))?;
        let stopped = self.ended().child_token();
        let release = stopped.clone().drop_guard();
        let connection = self.clone();
        let host = self.host().into();
        let task = tokio::spawn(async move {
            let relays = TaskTracker::new();
            let outcome = loop {
                let incoming = tokio::select! {
                    biased;
                    () = stopped.cancelled() => break Ok(()),
                    incoming = listener.accept() => incoming,
                };
                match incoming {
                    Ok((socket, peer)) => {
                        let (connection, target, stopped) = (connection.clone(), target.clone(), stopped.clone());
                        relays.spawn(async move {
                            let result = stopped
                                .run_until_cancelled(async {
                                    socket.set_nodelay(true).map_err(russh::Error::from).map_err(|source| connection.failure("configure a forwarded socket", source))?;
                                    let channel = connection.dial(target, peer).await?;
                                    relay(channel, socket).await.map_err(russh::Error::from).map_err(|source| connection.failure("relay a local forward", source))
                                })
                                .await;
                            result.into_iter().for_each(report);
                        });
                    }
                    Err(source) if matches!(source.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset) =>
                        tracing::debug!(%address, %source, "ignored aborted local forward connection"),
                    Err(source) => break Err(SshError::Listen { host: connection.host().to_owned(), address, source }),
                }
            };
            stopped.cancel();
            drop(listener);
            relays.close();
            relays.wait().await;
            outcome
        });
        Ok(Forward { host, address, port, listener: Listener::Local { release, task } })
    }
}
