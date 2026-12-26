use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::{Pin, pin};
use core::time::Duration;
use core::{fmt, mem::DropGuard};
use std::{io, path::PathBuf, sync::Arc};

use futures::{StreamExt, stream::FuturesUnordered};
use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelMsg, ChannelOpenFailure};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, copy_buf, duplex, split};
use tokio::net::{TcpListener, TcpStream, UnixStream, lookup_host};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};
use tokio_util::{either::Either, sync::CancellationToken};

use crate::client::{CancellableStream, Client, ConnectionState};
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
            Self::Tcp { host, port } => connect_tcp(lookup_host((host.as_ref(), *port)).await?).await.map(configure_tcp).map(Either::Left),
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

pub(crate) struct RemoteForward {
    address: Target,
    target: Option<Target>,
    ended: CancellationToken,
    released: CancellationToken,
    relays: TaskTracker,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DIRECT_CHANNELS]

impl Client {
    pub async fn direct(&self, target: Target) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let channel = self.open_direct_channel(target, (Ipv4Addr::LOCALHOST, 0).into(), &self.0.state.forwards).await?;
        let (stream, socket) = duplex(Config::default().maximum_packet_size as usize);
        let state = self.0.state.clone();
        let serving = state.ended.child_token().drop_guard();
        state.forwards.spawn(serving.token().clone().run_until_cancelled_owned(relay(channel, socket)));
        Ok(CancellableStream::new(Pin::new(DropGuard::new(stream, move |_| drop(serving))), state))
    }

    async fn open_direct_channel(&self, target: Target, peer: SocketAddr, tasks: &TaskTracker) -> Result<DropGuard<Channel<Msg>, impl FnOnce(Channel<Msg>) + use<>>, SshError> {
        let (connection, address) = (self.clone(), target.clone());
        let cleanup = tasks.token();
        let opening = tasks.spawn(async move {
            let handle = &connection.0.handle;
            let opened = match address {
                Target::Tcp { host, port } => handle.channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await,
                Target::Unix(path) => handle.channel_open_direct_streamlocal(path.display().to_string()).await,
            };
            opened.map(|channel| close_on_drop(channel, cleanup))
        });
        opening.await.map_err(io::Error::from)?.map_err(|source| match source {
            russh::Error::ChannelOpenFailure(reason) => SshError::ChannelOpen { host: self.host().to_owned(), address: target, reason },
            source => self.failure("open a direct forwarding channel", source),
        })
    }
}

// --- [LOCAL_FORWARDING]

impl Client {
    pub async fn forward_local(&self, bind: SocketAddr, target: Target) -> Result<Forward<SocketAddr>, SshError> {
        (!self.is_closed()).ok_or_else(|| self.failure("open a local forward", russh::Error::Disconnect))?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: bind, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let (connection, ended) = (self.clone(), self.0.state.ended.child_token());
        let serving = ended.clone().drop_guard();
        let released = self.0.state.forwards.spawn(async move {
            let relays = TaskTracker::new();
            ended.run_until_cancelled(connection.accept(listener, target, &ended, &relays)).await;
            relays.close();
            relays.wait().await;
            Ok(())
        });
        Ok(Forward { address, serving, released })
    }

    async fn accept(&self, listener: TcpListener, target: Target, ended: &CancellationToken, relays: &TaskTracker) -> ! {
        loop {
            match listener.accept().await {
                Ok((socket, peer)) => {
                    let (connection, target, tasks) = (self.clone(), target.clone(), relays.clone());
                    relays.spawn(ended.clone().run_until_cancelled_owned(async move {
                        match connection.open_direct_channel(target, peer, &tasks).await {
                            Ok(channel) => relay(channel, configure_tcp(socket)).await,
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
}

// --- [REMOTE_FORWARDING]

impl Client {
    pub async fn forward_remote(&self, address: Target, target: Option<Target>) -> Result<Forward<Target>, SshError> {
        let serving = self.0.state.ended.child_token().drop_guard();
        let (bound, released) = self.0.state.forwards.spawn(bind_remote(self.clone(), address, target, serving.token().clone())).await.map_err(io::Error::from)??;
        Ok(Forward { address: bound, serving, released })
    }
}

async fn bind_remote(connection: Client, address: Target, target: Option<Target>, ended: CancellationToken) -> Result<(Target, JoinHandle<Result<(), SshError>>), SshError> {
    let refused = || SshError::Forward { host: connection.host().to_owned(), address: address.clone() };
    let mut forwards = loop {
        let forwards = connection.0.state.remote_forwards.lock().await;
        match forwards.iter().find(|forward| forward.address == address) {
            None => break forwards,
            Some(previous) if previous.ended.is_cancelled() => {
                let released = previous.released.clone();
                drop(forwards);
                released.cancelled().await;
            }
            Some(_) => return Err(refused()),
        }
    };
    (!ended.is_cancelled()).ok_or_else(|| connection.failure("bind the remote forward", russh::Error::Disconnect))?;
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
    let released = CancellationToken::new().drop_guard();
    let relays = TaskTracker::new();
    forwards.push(RemoteForward { address: bound.clone(), target, ended: ended.clone(), released: released.token().clone(), relays: relays.clone() });
    drop(forwards);
    let endpoint = bound.clone();
    let tasks = connection.0.state.forwards.clone();
    let closing = tasks.spawn(async move {
        ended.cancelled().await;
        let cancelled = match &endpoint {
            Target::Tcp { host, port } => connection.0.handle.cancel_tcpip_forward(host.as_ref(), u32::from(*port)).await,
            Target::Unix(path) => connection.0.handle.cancel_streamlocal_forward(path.display().to_string()).await,
        };
        connection.0.state.remote_forwards.lock().await.retain(|forward| forward.address != endpoint);
        drop(released);
        relays.close();
        relays.wait().await;
        cancelled.map_err(|source| connection.failure("cancel the remote forward", source))
    });
    Ok((bound, closing))
}

pub(crate) async fn forward_incoming(state: Arc<ConnectionState>, connected: Target, channel: Channel<Msg>, reply: ChannelOpenHandle) {
    let forwarding = {
        let forwards = state.remote_forwards.lock().await;
        let mut matching = forwards
            .iter()
            .filter(|forward| match (&forward.address, &connected) {
                (Target::Tcp { port: bound, .. }, Target::Tcp { port, .. }) => bound == port,
                (address, connected) => address == connected,
            })
            .peekable();
        let matched = matching.next().and_then(|first| (first.address == connected || matching.peek().is_none()).then_some(first).or_else(|| matching.find(|forward| forward.address == connected)));
        matched.and_then(|forward| forward.target.clone().map(|target| (target, forward.ended.clone(), forward.relays.token())))
    };
    let Some((target, ended, cleanup)) = forwarding else { return };
    let relaying = async {
        match target.connect().await {
            Ok(socket) => {
                reply.accept().await;
                relay(close_on_drop(channel, cleanup), socket).await;
            }
            Err(error) => {
                tracing::warn!(%target, %error, "could not reach the target of a remote SSH forward");
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
            }
        }
    };
    ended.run_until_cancelled(relaying).await;
}

// --- [TCP_SOCKETS]

async fn connect_tcp(addresses: impl IntoIterator<Item = SocketAddr>) -> io::Result<TcpStream> {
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

fn configure_tcp(socket: TcpStream) -> TcpStream {
    let options = socket.set_nodelay(true).and_then(|()| Ok(sockopt::set_socket_keepalive(&socket, true)?));
    options.unwrap_or_else(|error| tracing::debug!(%error, "could not tune a socket of an SSH connection"));
    socket
}

// --- [STREAMS]

fn close_on_drop(channel: Channel<Msg>, cleanup: TaskTrackerToken) -> DropGuard<Channel<Msg>, impl FnOnce(Channel<Msg>)> {
    DropGuard::new(channel, move |channel| drop(cleanup.task_tracker().spawn(async move { channel.close().await })))
}

async fn relay(mut channel: DropGuard<Channel<Msg>, impl FnOnce(Channel<Msg>)>, socket: impl AsyncRead + AsyncWrite) {
    let read_closed = CancellationToken::new();
    let (from, mut to) = split(socket);
    let mut writer = pin!(channel.make_writer());
    let sending = async {
        copy_buf(&mut BufReader::with_capacity(Config::default().maximum_packet_size as usize, from), &mut writer).await?;
        writer.shutdown().await?;
        read_closed.cancelled().await;
        Ok::<_, io::Error>(())
    };
    let receiving = async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Data { data }) => to.write_all(&data).await?,
                Some(ChannelMsg::Eof) => {
                    to.shutdown().await?;
                    read_closed.cancel();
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
