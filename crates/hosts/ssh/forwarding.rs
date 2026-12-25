use core::fmt;
use core::mem::DropGuard;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::Pin;
use core::time::Duration;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelMsg, ChannelOpenFailure, ChannelReadHalf};
use rustix::net::sockopt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, duplex, join, split};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::{oneshot, watch};
use tokio::time::sleep;
use tokio_util::bytes::BytesMut;
use tokio_util::either::Either;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::client::{CancellableStream, Client, complete_or_release};
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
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
    async fn connect(&self) -> io::Result<Either<TcpStream, UnixStream>> {
        match self {
            Self::Tcp { host, port } => TcpStream::connect((host.as_ref(), *port)).await.map(tuned).map(Either::Left),
            Self::Unix(path) => UnixStream::connect(path).await.map(Either::Right),
        }
    }
}

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Forward({address})")]
pub struct Forward {
    address: SocketAddr,
    port: NonZero<u16>,
    serving: tokio_util::sync::DropGuard,
    released: oneshot::Receiver<Result<(), SshError>>,
}

impl Forward {
    #[must_use]
    pub const fn address(&self) -> SocketAddr { self.address }

    #[must_use]
    pub const fn port(&self) -> NonZero<u16> { self.port }

    pub async fn ended(&self) { self.serving.token().cancelled().await }

    pub async fn close(self) -> Result<(), SshError> {
        drop(self.serving);
        self.released.await.map_err(|_| russh::Error::RecvError)?
    }
}

#[derive(Clone)]
struct Relays {
    ended: CancellationToken,
    running: TaskTracker,
}

impl Relays {
    fn new(connection: &Client) -> Self { Self { ended: connection.0.state.ended.child_token(), running: TaskTracker::new() } }

    fn run<F: Future<Output = ()>>(&self, relaying: F) -> impl Future<Output = Option<()>> + use<F> { self.running.track_future(self.ended.clone().run_until_cancelled_owned(relaying)) }

    async fn settle(&self) {
        self.running.close();
        self.running.wait().await;
    }
}

#[derive(Clone)]
struct Route {
    host: String,
    port: Option<NonZero<u16>>,
    target: Option<Target>,
    relays: Relays,
}

impl Route {
    fn serves(&self, relays: &Relays) -> bool { TaskTracker::ptr_eq(&self.relays.running, &relays.running) }
}

#[derive(Clone, Default)]
pub(crate) struct Routes(watch::Sender<Vec<Route>>);

impl Routes {
    pub(crate) async fn incoming(self, host: String, port: u32, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let is_bound = |route: &Route| route.port.is_some_and(|bound| u32::from(bound.get()) == port);
        let is_settled = |routes: &Vec<Route>| routes.iter().all(|route| route.port.is_some()) || routes.iter().any(|route| route.host == host && is_bound(route));
        let route = self.0.subscribe().wait_for(is_settled).await.ok().and_then(|routes| {
            let bound = routes.iter().filter(|route| is_bound(route)).collect::<Vec<_>>();
            let named = bound.iter().find(|route| route.host == host).copied();
            named.or_else(|| bound.as_array::<1>().map(|&[sole]| sole)).cloned()
        });
        let Some(Route { target: Some(target), relays, .. }) = route else { return };
        let relaying = async move {
            match target.connect().await {
                Ok(socket) => {
                    reply.accept().await;
                    relay(channel, socket).await;
                }
                Err(error) => {
                    tracing::warn!(%target, %error, "could not reach the target of a remote SSH forward");
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                }
            }
        };
        relays.run(relaying).await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn direct(&self, target: Target) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let (mut read, write) = self.dial(target, (Ipv4Addr::LOCALHOST, 0).into()).await?.split();
        let (received, sink) = duplex(Config::default().maximum_packet_size as usize);
        let (ended, closed) = (self.0.state.ended.clone(), self.0.state.ended.child_token());
        let dropped = closed.clone();
        let writer: Pin<Box<dyn AsyncWrite + Send>> = Box::pin(write.make_writer());
        let sending = CancellableStream::new(Pin::new(DropGuard::new(writer, move |_| dropped.cancel())), closed.clone());
        tokio::spawn(async move {
            closed.run_until_cancelled(receive(&mut read, sink, &CancellationToken::new())).await;
            closed.cancel();
            write.close().await
        });
        Ok(join(CancellableStream::new(received, ended), sending))
    }

    async fn dial(&self, target: Target, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
        let opened = match &target {
            Target::Tcp { host, port } => {
                let (host, port) = (host.clone(), *port);
                self.channel(async move |connection| connection.0.handle.channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await).await
            }
            Target::Unix(path) => {
                let path = path.to_str().ok_or_else(|| SshError::Argument { found: path.display().to_string() })?.to_owned();
                self.channel(async move |connection| connection.0.handle.channel_open_direct_streamlocal(path).await).await
            }
        };
        opened.map_err(|source| match source {
            russh::Error::ChannelOpenFailure(reason) => SshError::ChannelOpen { host: self.host().to_owned(), address: target, reason },
            source => self.failure("open a direct forwarding channel", source),
        })
    }

    pub async fn forward_local(&self, bind: SocketAddr, target: Target) -> Result<Forward, SshError> {
        (!self.is_closed()).ok_or_else(|| self.failure("open a local forward", russh::Error::Disconnect))?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: bind, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let port = NonZero::new(address.port()).ok_or_else(|| listening(io::ErrorKind::AddrNotAvailable.into()))?;
        let (connection, relays, (releasing, released)) = (self.clone(), Relays::new(self), oneshot::channel());
        let serving = relays.ended.clone().drop_guard();
        tokio::spawn(async move {
            relays.ended.run_until_cancelled(connection.accept(listener, target, &relays)).await;
            relays.settle().await;
            drop(releasing.send(Ok(())));
        });
        Ok(Forward { address, port, serving, released })
    }

    async fn accept(&self, listener: TcpListener, target: Target, relays: &Relays) -> ! {
        loop {
            match listener.accept().await {
                Ok((socket, peer)) => {
                    let (connection, target) = (self.clone(), target.clone());
                    tokio::spawn(relays.run(async move {
                        match connection.dial(target, peer).await {
                            Ok(channel) => relay(channel, tuned(socket)).await,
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

    pub async fn forward_remote(&self, address: SocketAddr, target: Option<Target>) -> Result<Forward, SshError> {
        let (stated, relays) = (NonZero::new(address.port()), Relays::new(self));
        drop(self.0.state.routes.0.subscribe().wait_for(|routes| !routes.iter().any(|route| route.port == stated && route.relays.ended.is_cancelled())).await);
        let abandoning = relays.ended.clone().drop_guard();
        let forward = complete_or_release(bind(self.clone(), address, target, relays), async |forward| drop(forward)).await?;
        drop(abandoning.disarm());
        Ok(forward)
    }
}

async fn bind(connection: Client, address: SocketAddr, target: Option<Target>, relays: Relays) -> Result<Forward, SshError> {
    let (host, stated, routes) = (tcp_host(address), NonZero::new(address.port()), connection.0.state.routes.0.clone());
    let entered = Route { host: host.clone(), port: stated, target, relays: relays.clone() };
    routes.send_modify(|held| held.push(entered));
    let own = relays.clone();
    let entry = DropGuard::new(routes, move |table| table.send_modify(|held| held.retain(|route| !route.serves(&own))));
    let port = match (stated, connection.0.handle.tcpip_forward(host.as_str(), u32::from(address.port())).await) {
        (Some(port), Ok(_)) => Ok(port),
        (None, Ok(port)) => u16::try_from(port).ok().and_then(NonZero::new).ok_or_else(|| SshError::ForwardPort { host: connection.host().to_owned(), address, port }),
        (_, Err(russh::Error::RequestDenied)) => Err(SshError::Forward { host: connection.host().to_owned(), address }),
        (_, Err(source)) => Err(connection.failure("bind the remote forward", source)),
    }?;
    entry.send_modify(|held| held.iter_mut().filter(|route| route.serves(&relays)).for_each(|route| route.port = Some(port)));
    let mut bound = address;
    bound.set_port(port.get());
    let (serving, (releasing, released)) = (relays.ended.clone().drop_guard(), oneshot::channel());
    tokio::spawn(async move {
        relays.ended.cancelled().await;
        let request = connection.0.handle.cancel_tcpip_forward(host, NonZero::<u32>::from(port).get());
        let ((), cancelled) = tokio::join!(relays.settle(), connection.0.state.ended.run_until_cancelled(request));
        drop(entry);
        let answer = cancelled.unwrap_or(Ok(())).map_err(|source| connection.failure("cancel the remote forward", source));
        if let Err(Err(error)) = releasing.send(answer) {
            tracing::warn!(%error, "could not release a remote SSH forward");
        }
    });
    Ok(Forward { address: bound, port, serving, released })
}

fn tcp_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}

fn tuned(socket: TcpStream) -> TcpStream {
    let options = socket.set_nodelay(true).and_then(|()| Ok(sockopt::set_socket_keepalive(&socket, true)?));
    options.unwrap_or_else(|error| tracing::debug!(%error, "could not tune a socket of an SSH forward"));
    socket
}

async fn relay(channel: Channel<Msg>, socket: impl AsyncRead + AsyncWrite) {
    let ((mut read, write), (mut from, to)) = (channel.split(), split(socket));
    let write = DropGuard::new(write, |write| drop(tokio::spawn(async move { write.close().await })));
    let answered = CancellationToken::new();
    let sending = async {
        let (packet, mut held) = (Config::default().maximum_packet_size as usize, BytesMut::new());
        loop {
            held.reserve(packet);
            match from.read_buf(&mut held).await? {
                0 => break write.eof().await?,
                _ => write.data_bytes(held.split()).await?,
            }
        }
        answered.cancelled().await;
        Ok::<_, russh::Error>(())
    };
    let relayed = tokio::select! {
        biased;
        received = receive(&mut read, to, &answered) => received.map_err(russh::Error::from),
        sent = sending => sent,
    };
    relayed.unwrap_or_else(|error| tracing::debug!(%error, "a connection of an SSH forward broke off"));
}

async fn receive(read: &mut ChannelReadHalf, mut sink: impl AsyncWrite + Unpin, answered: &CancellationToken) -> io::Result<()> {
    loop {
        match read.wait().await {
            Some(ChannelMsg::Data { data }) => sink.write_all(&data).await?,
            Some(ChannelMsg::Eof) => {
                sink.shutdown().await?;
                answered.cancel();
            }
            Some(ChannelMsg::Close) | None => break Ok(()),
            Some(_) => (),
        }
    }
}
