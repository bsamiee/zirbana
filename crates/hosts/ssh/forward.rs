use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::io;
use std::sync::Arc;

use russh::client::Msg;
use russh::{Channel, ChannelStream};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::connection::Connection;
use crate::error::SshError;

// --- [CONSTANTS] -----------------------------------------------------------------------

const LOOPBACK: &str = "127.0.0.1";

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Forward {
    port: NonZero<u16>,
    release: oneshot::Sender<()>,
    closed: oneshot::Receiver<Result<(), SshError>>,
}

impl Forward {
    #[must_use]
    pub const fn port(&self) -> NonZero<u16> { self.port }

    pub async fn close(self) -> Result<(), SshError> {
        let Self { port: _, release, closed } = self;
        drop(release);
        closed.await.map_err(|_| russh::Error::Disconnect)?
    }
}

#[derive(Debug)]
#[must_use]
pub struct LocalForward {
    port: NonZero<u16>,
    release: DropGuard,
    task: JoinHandle<Result<(), SshError>>,
}

impl LocalForward {
    #[must_use]
    pub const fn address(&self) -> SocketAddr { SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port.get())) }

    #[must_use]
    pub const fn port(&self) -> NonZero<u16> { self.port }

    pub async fn close(self) -> Result<(), SshError> {
        let Self { port: _, release, task } = self;
        drop(release);
        task.await.map_err(|source| russh::Error::IO(source.into()))?
    }
}

impl Connection {
    pub async fn direct_tcp(&self, address: SocketAddr) -> Result<ChannelStream<Msg>, SshError> {
        channel(self, address, (Ipv4Addr::LOCALHOST, 0).into()).await.map(Channel::into_stream)
    }

    pub async fn reserve(&self) -> Result<Forward, SshError> { opened(self, None, None).await }

    pub async fn forward(&self, local: SocketAddr, port: Option<NonZero<u16>>) -> Result<Forward, SshError> { opened(self, port, Some(local)).await }

    pub async fn listen(&self, remote: SocketAddr) -> Result<LocalForward, SshError> {
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: remote, source };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(listening)?;
        let local = listener.local_addr().map_err(listening)?;
        let port = NonZero::new(local.port()).ok_or_else(|| listening(io::ErrorKind::AddrNotAvailable.into()))?;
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
                        Err(source) => break Err(SshError::Listen { host: connection.host().to_owned(), address: remote, source }),
                        Ok((socket, peer)) => {
                            let (connection, stopped) = (connection.clone(), stopped.clone());
                            relays.spawn(async move {
                                let forwarding = async {
                                    let opened = channel(&connection, remote, peer).await?;
                                    relay(opened, socket, &stopped).await.map_err(SshError::from)
                                };
                                if let Err(error) = forwarding.await {
                                    tracing::warn!(host = connection.host(), %remote, %error, "a local SSH forward ended in failure");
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
        Ok(LocalForward { port, release, task })
    }
}

pub(crate) struct Route {
    pub(crate) local: Option<SocketAddr>,
    pub(crate) ended: CancellationToken,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn opened(connection: &Connection, port: Option<NonZero<u16>>, local: Option<SocketAddr>) -> Result<Forward, SshError> {
    let connection = connection.clone();
    let (announced, opened) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let (finished, closed) = oneshot::channel();
    tokio::spawn(async move {
        if announced.is_closed() {
            return;
        }
        let binding = connection.forwarding.lock().await;
        match bind(&connection, port).await {
            Err(error) => drop(announced.send(Err(error))),
            Ok(port) => {
                let remote = u32::from(port.get());
                let route = Arc::new(Route { local, ended: connection.ended.child_token() });
                connection.forwards.lock().insert(remote, route.clone());
                drop(binding);
                drop(announced.send(Ok(port)));
                tokio::select! {
                    _ = released => (),
                    () = connection.ended.cancelled() => (),
                }
                route.ended.cancel();
                let _retirement = connection.forwarding.lock().await;
                let owned = match connection.forwards.lock().entry(remote) {
                    Entry::Occupied(held) if Arc::ptr_eq(held.get(), &route) => Some(held.remove()),
                    Entry::Occupied(_) | Entry::Vacant(_) => None,
                };
                let cancelled = match owned {
                    Some(_) => tokio::select! {
                        biased;
                        () = connection.ended.cancelled() => Ok(()),
                        cancelled = connection.handle.cancel_tcpip_forward(LOOPBACK, remote) => cancelled.map_err(SshError::from),
                    },
                    None => Ok(()),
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

async fn bind(connection: &Connection, port: Option<NonZero<u16>>) -> Result<NonZero<u16>, SshError> {
    match connection.handle.tcpip_forward(LOOPBACK, port.map_or(0, |port| u32::from(port.get()))).await {
        Ok(bound) => port.or_else(|| u16::try_from(bound).ok().and_then(NonZero::new)).ok_or_else(|| SshError::BoundPort { host: connection.host().to_owned(), port: bound }),
        Err(russh::Error::RequestDenied) => Err(SshError::Forward { host: connection.host().to_owned(), port }),
        Err(error) => Err(error.into()),
    }
}

async fn channel(connection: &Connection, address: SocketAddr, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
    match connection.channel(async move |handle| handle.channel_open_direct_tcpip(address.ip().to_string(), address.port().into(), peer.ip().to_string(), peer.port().into()).await).await {
        Ok(open) => Ok(open),
        Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: connection.host().to_owned(), address, reason }),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn relay(channel: Channel<Msg>, mut socket: TcpStream, ended: &CancellationToken) -> Result<(), russh::Error> {
    let mut channel = channel.into_stream();
    tokio::select! {
        biased;
        () = ended.cancelled() => Ok(()),
        result = copy_bidirectional(&mut channel, &mut socket) => result.map(drop).map_err(russh::Error::from),
    }
}
