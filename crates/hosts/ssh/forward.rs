use core::future;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;

use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::connection::closing;
use crate::{Connection, SshError, Unforwarded};

// --- [CONSTANTS] -----------------------------------------------------------------------

const LOOPBACK: &str = "127.0.0.1";

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Forward<Port = u32> {
    port: Port,
    release: oneshot::Sender<()>,
    closed: oneshot::Receiver<Result<(), SshError>>,
}

impl<Port: Copy> Forward<Port> {
    #[must_use]
    pub const fn port(&self) -> Port { self.port }
}

impl<Port> Forward<Port> {
    pub async fn close(self) -> Result<(), SshError> {
        let Self { port: _, release, closed } = self;
        drop(release);
        closed.await.map_err(|_| russh::Error::Disconnect)?
    }
}

#[derive(Debug)]
#[must_use]
pub struct LocalForward {
    address: SocketAddr,
    release: DropGuard,
    task: JoinHandle<Result<(), SshError>>,
}

impl LocalForward {
    #[must_use]
    pub const fn address(&self) -> SocketAddr { self.address }

    pub async fn close(self) -> Result<(), SshError> {
        let Self { address: _, release, task } = self;
        drop(release);
        task.await.map_err(|source| russh::Error::IO(source.into()))?
    }
}

impl Connection {
    pub async fn reserve(&self) -> Result<Forward<NonZero<u16>>, SshError> {
        let Forward { port, release, closed } = opened(self, 0, None).await?;
        let port = u16::try_from(port).ok().and_then(NonZero::new).ok_or_else(|| SshError::BoundPort { host: self.host().to_owned(), port })?;
        Ok(Forward { port, release, closed })
    }

    pub async fn listen(&self, remote: NonZero<u16>) -> Result<LocalForward, SshError> {
        let address = (Ipv4Addr::LOCALHOST, remote.get()).into();
        let listening = |source| SshError::Listen { host: self.host().to_owned(), port: remote, source };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(listening)?;
        let local = listener.local_addr().map_err(listening)?;
        let stopped = self.ended.child_token();
        let (release, connection) = (stopped.clone().drop_guard(), self.clone());
        let task = tokio::spawn(async move {
            let mut relays = JoinSet::new();
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = stopped.cancelled() => break Ok(()),
                    Some(ready) = relays.join_next() => match ready {
                        Ok(()) => {},
                        Err(source) => break Err(russh::Error::IO(source.into()).into()),
                    },
                    incoming = listener.accept() => match incoming {
                        Err(source) => break Err(SshError::Listen { host: connection.host().to_owned(), port: remote, source }),
                        Ok((socket, peer)) => {
                            let (connection, stopped) = (connection.clone(), stopped.clone());
                            relays.spawn(async move {
                                let forwarding = async {
                                    let opened = channel(&connection, address, peer).await?;
                                    relay(opened, socket, &stopped).await.map_err(SshError::from)
                                };
                                if let Err(error) = forwarding.await {
                                    tracing::warn!(host = connection.host(), %address, %error, "a local SSH forward ended in failure");
                                }
                            });
                        }
                    }
                }
            };
            drop(listener);
            relays.shutdown().await;
            outcome
        });
        Ok(LocalForward { address: local, release, task })
    }
}

#[derive(Clone)]
pub(crate) struct Route {
    pub(crate) local: SocketAddr,
    pub(crate) ended: CancellationToken,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn forwarded(connection: &Connection, port: u32, local: SocketAddr) -> Result<Forward, SshError> { opened(connection, port, Some(local)).await }

async fn opened(connection: &Connection, port: u32, local: Option<SocketAddr>) -> Result<Forward, SshError> {
    let connection = connection.clone();
    let (announced, opened) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let (finished, closed) = oneshot::channel();
    tokio::spawn(async move {
        if announced.is_closed() {
            return;
        }
        match bind(&connection, port).await {
            Err(error) => drop(announced.send(Err(error))),
            Ok(port) => {
                let ended = local.map(|local| {
                    let ended = connection.ended.child_token();
                    connection.forwards.lock().insert(port, Route { local, ended: ended.clone() });
                    ended
                });
                drop(announced.send(Ok(port)));
                tokio::select! {
                    _ = released => (),
                    () = connection.ended.cancelled() => (),
                }
                ended.into_iter().for_each(|ended| {
                    ended.cancel();
                    connection.forwards.lock().remove(&port);
                });
                let cancelled = tokio::select! {
                    biased;
                    () = connection.ended.cancelled() => Ok(()),
                    cancelled = connection.handle.cancel_tcpip_forward(LOOPBACK, port) => cancelled.map_err(SshError::from),
                };
                if let Err(Err(error)) = finished.send(cancelled) {
                    tracing::warn!(%port, %error, "the remote port could not close");
                }
            }
        }
    });
    let bound = opened.await.map_err(|_| russh::Error::Disconnect)??;
    Ok(Forward { port: bound, release, closed })
}

async fn bind(connection: &Connection, port: u32) -> Result<u32, SshError> {
    let refused = |reason| SshError::Forward { host: connection.host().to_owned(), port, reason };
    match (connection.handle.tcpip_forward(LOOPBACK, port).await, port) {
        (Ok(bound), 0) | (Ok(_), bound) => Ok(bound),
        (Err(russh::Error::RequestDenied), 1..) => match connection.channel(async move |handle| handle.channel_open_direct_tcpip(LOOPBACK, port, LOOPBACK, 0).await).await {
            Ok(probe) => {
                let (_, write) = probe.split();
                drop(closing(write));
                Err(refused(Unforwarded::Held))
            }
            Err(russh::Error::ChannelOpenFailure(_)) => Err(refused(Unforwarded::Disallowed)),
            Err(error) => Err(error.into()),
        },
        (Err(russh::Error::RequestDenied), 0) => Err(refused(Unforwarded::Disallowed)),
        (Err(error), _) => Err(error.into()),
    }
}

pub async fn direct(connection: &Connection, address: SocketAddr) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, SshError> {
    channel(connection, address, (Ipv4Addr::LOCALHOST, 0).into()).await.map(Channel::into_stream)
}

async fn channel(connection: &Connection, address: SocketAddr, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
    match connection.channel(async move |handle| handle.channel_open_direct_tcpip(address.ip().to_string(), address.port().into(), peer.ip().to_string(), peer.port().into()).await).await {
        Ok(open) => Ok(open),
        Err(russh::Error::ChannelOpenFailure(_)) => Err(SshError::ChannelOpen { host: connection.host().to_owned(), address }),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn relay(channel: Channel<Msg>, mut socket: TcpStream, ended: &CancellationToken) -> Result<(), russh::Error> {
    let (mut read, write) = channel.split();
    let write = closing(write);
    let (input, mut output) = socket.split();
    let sending = async {
        write.data(input).await?;
        write.eof().await?;
        future::pending().await
    };
    let receiving = async {
        while let Some(message) = read.wait().await {
            match message {
                ChannelMsg::Data { data } => output.write_all(&data).await?,
                ChannelMsg::Eof => output.shutdown().await?,
                ChannelMsg::Close => break,
                _ => (),
            }
        }
        Ok(())
    };
    tokio::select! {
        biased;
        () = ended.cancelled() => Ok(()),
        received = receiving => received,
        sent = sending => sent,
    }
}
