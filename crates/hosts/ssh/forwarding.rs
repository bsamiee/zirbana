use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::{Pin, pin};
use core::time::Duration;
use core::{fmt, mem::DropGuard};
use std::{io, path::PathBuf, sync::Arc};

use futures::{StreamExt, stream::FuturesUnordered};
use itertools::Itertools;
use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelMsg, ChannelOpenFailure};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, copy_buf, duplex, split};
use tokio::net::{TcpListener, TcpStream, UnixStream, lookup_host};
use tokio::time::{sleep, timeout};
use tokio::{runtime::Handle, task::JoinHandle};
use tokio_util::either::Either;
use tokio_util::sync::CancellationToken;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

use crate::client::Client;
use crate::connection::{CancellableStream, ConnectionState};
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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
    target: Option<Target>,
    ended: CancellationToken,
    tasks: TaskTracker,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DIRECT_CHANNELS]

impl Client {
    pub async fn direct(&self, target: Target) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let channel = DropGuard::dismiss(self.open_channel(target, (Ipv4Addr::LOCALHOST, 0).into()).await?);
        let (stream, socket) = duplex(Config::default().maximum_packet_size as usize);
        let (connection, read_closed) = (self.clone(), CancellationToken::new());
        let dropped = read_closed.clone().drop_guard();
        self.0.state.forwards.spawn(async move { relay(channel, socket, &connection.0.state.ended, read_closed).await });
        Ok(CancellableStream::new(Pin::new(DropGuard::new(stream, move |_| drop(dropped))), self.0.state.clone()))
    }

    async fn open_channel(&self, target: Target, peer: SocketAddr) -> Result<DropGuard<Channel<Msg>, impl FnOnce(Channel<Msg>) + use<>>, SshError> {
        let connection = self.clone();
        let opening = self.0.state.forwards.spawn(async move {
            let (handle, state) = (&connection.0.handle, &connection.0.state);
            let opened = match &target {
                Target::Tcp { host, port } => handle.channel_open_direct_tcpip(host.as_ref(), u32::from(*port), tcp_host(peer), u32::from(peer.port())).await,
                Target::Unix(path) => handle.channel_open_direct_streamlocal(path.display().to_string()).await,
            };
            let channel = match opened {
                Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: state.host.to_string(), address: target, reason }),
                opened => state.check(opened).await,
            }?;
            let (tasks, runtime) = (state.forwards.clone(), Handle::current());
            Ok::<_, SshError>(DropGuard::new(channel, move |abandoned: Channel<Msg>| drop(tasks.spawn_on(async move { abandoned.close().await }, &runtime))))
        });
        opening.await.map_err(io::Error::from)?
    }
}

// --- [LOCAL_FORWARDING]

impl Client {
    pub async fn forward_local(&self, bind: SocketAddr, target: Target) -> Result<Forward<SocketAddr>, SshError> {
        let state = &self.0.state;
        (!state.ended.is_cancelled()).ok_or_else(|| state.disconnection())?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: bind, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let (connection, ended) = (self.clone(), state.ended.child_token());
        let serving = ended.clone().drop_guard();
        let released = state.forwards.spawn(async move {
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
                    let (connection, target, ended) = (self.clone(), target.clone(), ended.clone());
                    relays.spawn(async move {
                        match ended.run_until_cancelled(connection.open_channel(target, peer)).await {
                            Some(Ok(channel)) => relay(DropGuard::dismiss(channel), configure_tcp(socket), &ended, CancellationToken::new()).await,
                            Some(Err(error)) => tracing::warn!(%error, "could not carry a connection of a local SSH forward"),
                            None => (),
                        }
                    });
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
        self.0.state.forwards.spawn(self.clone().listen(address, target)).await.map_err(io::Error::from)?
    }

    async fn listen(self, address: Target, target: Option<Target>) -> Result<Forward<Target>, SshError> {
        let refusal = || SshError::Forward { host: self.host().to_owned(), address: address.clone() };
        let mut forwards = loop {
            let forwards = self.0.state.remote_forwards.lock().await;
            match forwards.get(&address) {
                None => break forwards,
                Some(previous) if previous.ended.is_cancelled() => {
                    let tasks = previous.tasks.clone();
                    drop(forwards);
                    tasks.wait().await;
                }
                Some(_) => return Err(refusal()),
            }
        };
        let answer = match &address {
            Target::Tcp { host, port } => {
                let answer = self.0.handle.tcpip_forward(host.as_ref(), u32::from(*port)).await;
                answer.map(|chosen| Target::Tcp { host: host.clone(), port: u16::try_from(chosen).unwrap_or_default().max(*port) })
            }
            Target::Unix(path) => self.0.handle.streamlocal_forward(path.display().to_string()).await.map(|()| address.clone()),
        };
        let bound = match answer {
            Ok(Target::Tcp { port: 0, .. }) | Err(russh::Error::RequestDenied) => Err(refusal()),
            answer => self.0.state.check(answer).await,
        }?;
        let (serving, tasks) = (self.0.state.ended.child_token().drop_guard(), TaskTracker::new());
        tasks.close();
        let released = self.0.state.forwards.spawn(self.clone().release(bound.clone(), serving.token().clone(), tasks.token()));
        forwards.insert(bound.clone(), RemoteForward { target, ended: serving.token().clone(), tasks });
        Ok(Forward { address: bound, serving, released })
    }

    async fn release(self, address: Target, ended: CancellationToken, listening: TaskTrackerToken) -> Result<(), SshError> {
        ended.cancelled().await;
        let cancelled = match &address {
            Target::Tcp { host, port } => self.0.handle.cancel_tcpip_forward(host.as_ref(), u32::from(*port)).await,
            Target::Unix(path) => self.0.handle.cancel_streamlocal_forward(path.display().to_string()).await,
        };
        self.0.state.remote_forwards.lock().await.remove(&address);
        let tasks = listening.task_tracker().clone();
        drop(listening);
        tasks.wait().await;
        match cancelled {
            Err(russh::Error::RequestDenied) => Err(SshError::Forward { host: self.host().to_owned(), address }),
            cancelled => self.0.state.check(cancelled).await,
        }
    }
}

pub(crate) async fn forward_incoming(state: Arc<ConnectionState>, connected: Target, channel: Channel<Msg>, reply: ChannelOpenHandle) {
    let serving = {
        let forwards = state.remote_forwards.lock().await;
        let shares_port = |address: &Target| matches!((address, &connected), (Target::Tcp { port: bound, .. }, Target::Tcp { port, .. }) if bound == port);
        let forward = forwards.get(&connected).or_else(|| forwards.iter().filter(|(address, _)| shares_port(address)).map(|(_, forward)| forward).exactly_one().ok());
        forward.and_then(|RemoteForward { target, ended, tasks }| Some((target.clone()?, ended.clone(), tasks.token())))
    };
    let Some((target, ended, _serving)) = serving else { return };
    match ended.run_until_cancelled(target.connect()).await {
        Some(Ok(socket)) => {
            reply.accept().await;
            relay(channel, socket, &ended, CancellationToken::new()).await;
        }
        Some(Err(error)) => {
            tracing::warn!(%target, %error, "could not reach the target of a remote SSH forward");
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
        }
        None => (),
    }
}

// --- [STREAMS]

async fn relay(channel: Channel<Msg>, socket: impl AsyncRead + AsyncWrite, ended: &CancellationToken, read_closed: CancellationToken) {
    let (mut read, write) = channel.split();
    let relaying = async {
        let (from, mut to) = split(socket);
        let mut writer = pin!(write.make_writer());
        let sending = async {
            copy_buf(&mut BufReader::with_capacity(Config::default().maximum_packet_size as usize, from), &mut writer).await?;
            writer.shutdown().await?;
            read_closed.cancelled().await;
            Ok::<_, io::Error>(())
        };
        let receiving = async {
            loop {
                match read.wait().await {
                    Some(ChannelMsg::Data { data }) => to.write_all(&data).await.unwrap_or_else(|_| read_closed.cancel()),
                    Some(ChannelMsg::Eof) => {
                        drop(to.shutdown().await);
                        read_closed.cancel();
                    }
                    Some(ChannelMsg::Close) | None => break,
                    Some(_) => (),
                }
            }
        };
        tokio::select! {
            biased;
            () = receiving => Ok(()),
            sent = sending => sent,
        }
    };
    let relayed = ended.run_until_cancelled(relaying).await.unwrap_or(Ok(()));
    relayed.unwrap_or_else(|error| tracing::debug!(%error, "a connection of an SSH forward broke off"));
    drop(write.close().await);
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
