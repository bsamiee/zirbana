use core::fmt;
use core::mem::DropGuard;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelMsg, ChannelOpenFailure};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, copy_buf, duplex, split};
use tokio::net::{TcpListener, TcpStream, UnixStream, lookup_host};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_util::either::Either;
use tokio_util::sync::CancellationToken;

use crate::client::{CancellableStream, Client, SessionState};
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Tcp { host: Arc<str>, port: u16 },
    Unix(PathBuf),
}

impl From<SocketAddr> for Target {
    fn from(address: SocketAddr) -> Self { Self::Tcp { host: tcp_host(address).into(), port: address.port() } }
}

impl fmt::Display for Target {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp { host, port } if host.contains(':') => write!(output, "[{host}]:{port}"),
            Self::Tcp { host, port } => write!(output, "{host}:{port}"),
            Self::Unix(path) => write!(output, "{}", path.display()),
        }
    }
}

impl Target {
    #[must_use]
    pub const fn port(&self) -> Option<NonZero<u16>> {
        match self {
            Self::Tcp { port, .. } => NonZero::new(*port),
            Self::Unix(_) => None,
        }
    }

    pub(crate) async fn connect(&self) -> io::Result<Either<TcpStream, UnixStream>> {
        match self {
            Self::Tcp { host, port } => first_to_connect(lookup_host((host.as_ref(), *port)).await?).await.map(tuned).map(Either::Left),
            Self::Unix(path) => UnixStream::connect(path).await.map(Either::Right),
        }
    }
}

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Forward({address})")]
pub struct Forward<Address> {
    address: Address,
    serving: tokio_util::sync::DropGuard,
    released: JoinHandle<Result<(), SshError>>,
}

impl<Address> Forward<Address> {
    #[must_use]
    pub const fn address(&self) -> &Address { &self.address }

    pub async fn ended(&self) { self.serving.token().cancelled().await }

    pub async fn close(self) -> Result<(), SshError> {
        drop(self.serving);
        self.released.await.map_err(io::Error::from)?
    }
}

#[derive(Clone)]
pub(crate) struct Route {
    address: Target,
    target: Option<Target>,
    ended: CancellationToken,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn direct(&self, target: Target) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let channel = self.dial(target, (Ipv4Addr::LOCALHOST, 0).into()).await?;
        let (near, far) = duplex(Config::default().maximum_packet_size as usize);
        let (state, answered) = (self.0.state.clone(), CancellationToken::new());
        tokio::spawn(state.ended.clone().run_until_cancelled_owned(relay(channel, far, answered.clone())));
        Ok(CancellableStream::new(Pin::new(DropGuard::new(near, move |_| answered.cancel())), state))
    }

    async fn dial(&self, target: Target, peer: SocketAddr) -> Result<DropGuard<Channel<Msg>, fn(Channel<Msg>)>, SshError> {
        let (connection, address) = (self.clone(), target.clone());
        let opening = tokio::spawn(async move {
            let handle = &connection.0.handle;
            let opened = match address {
                Target::Tcp { host, port } => handle.channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await,
                Target::Unix(path) => handle.channel_open_direct_streamlocal(path.display().to_string()).await,
            };
            opened.map(closing)
        });
        opening.await.unwrap_or(Err(russh::Error::Disconnect)).map_err(|source| match source {
            russh::Error::ChannelOpenFailure(reason) => SshError::ChannelOpen { host: self.host().to_owned(), address: target, reason },
            source => self.failure("open a direct forwarding channel", source),
        })
    }

    pub async fn forward_local(&self, bind: SocketAddr, target: Target) -> Result<Forward<SocketAddr>, SshError> {
        (!self.is_closed()).ok_or_else(|| self.failure("open a local forward", russh::Error::Disconnect))?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: bind, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let (connection, ended) = (self.clone(), self.0.state.ended.child_token());
        let serving = ended.clone().drop_guard();
        let released = tokio::spawn(async move {
            ended.run_until_cancelled(connection.accept(listener, target, &ended)).await;
            Ok(())
        });
        Ok(Forward { address, serving, released })
    }

    async fn accept(&self, listener: TcpListener, target: Target, ended: &CancellationToken) -> ! {
        loop {
            match listener.accept().await {
                Ok((socket, peer)) => {
                    let (connection, target) = (self.clone(), target.clone());
                    tokio::spawn(ended.clone().run_until_cancelled_owned(async move {
                        match connection.dial(target, peer).await {
                            Ok(channel) => relay(channel, tuned(socket), CancellationToken::new()).await,
                            Err(error) => tracing::warn!(%error, "could not carry a connection of a local SSH forward"),
                        }
                    }));
                }
                Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset) =>
                    tracing::debug!(%error, "ignored an aborted connection of a local SSH forward"),
                Err(error) => {
                    tracing::warn!(%error, "could not accept a connection of a local SSH forward");
                    sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    pub async fn forward_remote(&self, address: Target, target: Option<Target>) -> Result<Forward<Target>, SshError> {
        let serving = self.0.state.ended.child_token().drop_guard();
        let binding = tokio::spawn(bind(self.clone(), address, target, serving.token().clone()));
        let (bound, released) = binding.await.map_err(io::Error::from)??;
        Ok(Forward { address: bound, serving, released })
    }

    async fn release(&self, routes: &mut Vec<Route>) -> Result<(), SshError> {
        for Route { address, .. } in routes.extract_if(.., |route| route.ended.is_cancelled()) {
            let cancelled = match address {
                Target::Tcp { host, port } => self.0.handle.cancel_tcpip_forward(host.as_ref(), u32::from(port)).await,
                Target::Unix(path) => self.0.handle.cancel_streamlocal_forward(path.display().to_string()).await,
            };
            if let Err(source @ russh::Error::RequestDenied) = cancelled {
                return Err(self.failure("cancel the remote forward", source));
            }
        }
        Ok(())
    }
}

async fn bind(connection: Client, address: Target, target: Option<Target>, ended: CancellationToken) -> Result<(Target, JoinHandle<Result<(), SshError>>), SshError> {
    let mut routes = connection.0.state.routes.lock().await;
    drop(connection.release(&mut routes).await);
    let refused = || SshError::Forward { host: connection.host().to_owned(), address: address.clone() };
    routes.iter().all(|route| route.address != address).ok_or_else(refused)?;
    let handle = &connection.0.handle;
    let answered = match &address {
        Target::Tcp { host, port } =>
            handle.tcpip_forward(host.as_ref(), u32::from(*port)).await.map(|chosen| Target::Tcp { host: host.clone(), port: u16::try_from(chosen).unwrap_or_default().max(*port) }),
        Target::Unix(path) => handle.streamlocal_forward(path.display().to_string()).await.map(|()| address.clone()),
    };
    let bound = match answered {
        Ok(Target::Tcp { port: 0, .. }) | Err(russh::Error::RequestDenied) => Err(refused()),
        Ok(bound) => Ok(bound),
        Err(source) => Err(connection.failure("bind the remote forward", source)),
    }?;
    routes.push(Route { address: bound.clone(), target, ended: ended.clone() });
    drop(routes);
    let released = tokio::spawn(async move {
        ended.cancelled().await;
        connection.release(&mut *connection.0.state.routes.lock().await).await
    });
    Ok((bound, released))
}

pub(crate) async fn incoming(state: Arc<SessionState>, connected: Target, channel: Channel<Msg>, reply: ChannelOpenHandle) {
    let route = {
        let routes = state.routes.lock().await;
        let bound = routes.iter().filter(|route| match (&route.address, &connected) {
            (Target::Tcp { port: bound, .. }, Target::Tcp { port, .. }) => bound == port,
            (address, connected) => address == connected,
        });
        let bound = bound.collect::<Vec<_>>();
        bound.iter().find(|route| bound.len() == 1 || route.address == connected).copied().cloned()
    };
    let Some(Route { target: Some(target), ended, .. }) = route else { return };
    let relaying = async {
        match target.connect().await {
            Ok(socket) => {
                reply.accept().await;
                relay(closing(channel), socket, CancellationToken::new()).await;
            }
            Err(error) => {
                tracing::warn!(%target, %error, "could not reach the target of a remote SSH forward");
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
            }
        }
    };
    ended.run_until_cancelled(relaying).await;
}

async fn first_to_connect(addresses: impl IntoIterator<Item = SocketAddr>) -> io::Result<TcpStream> {
    const STAGGER: Duration = Duration::from_millis(250);
    let (mut addresses, mut attempts) = (addresses.into_iter(), FuturesUnordered::new());
    let mut failure = io::Error::from(io::ErrorKind::AddrNotAvailable);
    loop {
        attempts.extend(addresses.next().map(TcpStream::connect));
        match timeout(STAGGER, attempts.next()).await {
            Ok(Some(Ok(socket))) => break Ok(socket),
            Ok(Some(Err(error))) => failure = error,
            Ok(None) => break Err(failure),
            Err(_) => (),
        }
    }
}

fn tcp_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}

fn tuned(socket: TcpStream) -> TcpStream {
    let options = socket.set_nodelay(true).and_then(|()| Ok(sockopt::set_socket_keepalive(&socket, true)?));
    options.unwrap_or_else(|error| tracing::debug!(%error, "could not tune a socket of an SSH connection"));
    socket
}

fn closing(channel: Channel<Msg>) -> DropGuard<Channel<Msg>, fn(Channel<Msg>)> { DropGuard::new(channel, |channel| drop(tokio::spawn(async move { channel.close().await }))) }

async fn relay(mut channel: DropGuard<Channel<Msg>, fn(Channel<Msg>)>, socket: impl AsyncRead + AsyncWrite, answered: CancellationToken) {
    let (from, mut to) = split(socket);
    let mut writer = pin!(channel.make_writer());
    let sending = async {
        copy_buf(&mut BufReader::with_capacity(Config::default().maximum_packet_size as usize, from), &mut writer).await?;
        writer.shutdown().await?;
        answered.cancelled().await;
        Ok::<_, io::Error>(())
    };
    let receiving = async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Data { data }) => to.write_all(&data).await?,
                Some(ChannelMsg::Eof) => {
                    to.shutdown().await?;
                    answered.cancel();
                }
                Some(ChannelMsg::Close) | None => break Ok(()),
                Some(_) => (),
            }
        }
    };
    let relayed = tokio::select! {
        biased;
        received = receiving => received,
        sent = sending => sent,
    };
    relayed.unwrap_or_else(|error| tracing::debug!(%error, "a connection of an SSH forward broke off"));
}
