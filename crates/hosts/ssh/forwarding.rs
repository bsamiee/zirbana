use core::fmt;
use core::mem::DropGuard;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::{Pin, pin};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelMsg, ChannelOpenFailure};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, copy_buf};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, OwnedMutexGuard};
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

#[must_use]
#[derive(derive_more::Debug)]
#[debug("Forward({address})")]
pub struct Forward {
    address: SocketAddr,
    port: NonZero<u16>,
    ended: CancellationToken,
    release: Option<Pin<Box<dyn Future<Output = Result<(), SshError>> + Send + Sync>>>,
    runtime: Handle,
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.ended.cancel();
        if let Some(release) = self.release.take() {
            self.runtime.spawn(async { report(release.await) });
        }
    }
}

impl Forward {
    fn new((address, port): (SocketAddr, NonZero<u16>), ended: CancellationToken, release: impl Future<Output = Result<(), SshError>> + Send + Sync + 'static) -> Self {
        Self { address, port, ended, release: Some(Box::pin(release)), runtime: Handle::current() }
    }

    #[must_use]
    pub const fn address(&self) -> SocketAddr { self.address }

    #[must_use]
    pub const fn port(&self) -> NonZero<u16> { self.port }

    pub async fn close(mut self) -> Result<(), SshError> {
        self.ended.cancel();
        match self.release.take() {
            Some(release) => complete_or_release(release, async |result| report(result)).await,
            None => Ok(()),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Routes(Arc<Mutex<BTreeMap<SocketAddr, Route>>>);

#[derive(Clone)]
struct Route {
    target: Option<SocketAddr>,
    ended: CancellationToken,
    relays: TaskTracker,
}

impl Routes {
    pub(crate) async fn incoming(self, host: String, port: u32, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let Some(Route { target: Some(target), ended, relays }) = self.find(&host, port).await else { return };
        relays.spawn(async move {
            let relaying = async {
                match TcpStream::connect(target).await {
                    Ok(socket) => {
                        reply.accept().await;
                        relay(channel, socket).await
                    }
                    Err(error) => {
                        reply.reject(ChannelOpenFailure::ConnectFailed).await;
                        Err(error)
                    }
                }
            };
            if let Some(Err(error)) = ended.run_until_cancelled(relaying).await {
                tracing::warn!(%target, %error, "could not relay a remote SSH forward");
            }
        });
    }

    async fn find(&self, host: &str, port: u32) -> Option<Route> {
        let port = u16::try_from(port).ok()?;
        let reached: Vec<SocketAddr> = match host {
            "localhost" => vec![(Ipv4Addr::LOCALHOST, port).into(), (Ipv6Addr::LOCALHOST, port).into()],
            host => vec![host.parse::<IpAddr>().map(|ip| (ip, port).into()).or_else(|_| format!("[{host}]:{port}").parse()).ok()?],
        };
        let any = |bound: &SocketAddr| bound.port() == port && bound.ip().is_unspecified() && reached.iter().any(|exact| exact.is_ipv4() == bound.is_ipv4());
        let table = self.0.lock().await;
        let exact = table.iter().filter(|(bound, _)| reached.contains(bound)).map(|(_, route)| route).collect::<Vec<_>>();
        let matching = if exact.is_empty() { table.iter().filter(|(bound, _)| any(bound)).map(|(_, route)| route).collect() } else { exact };
        matching.as_array::<1>().map(|&[route]| route.clone())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn direct(&self, target: Target) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, SshError> {
        let channel = self.dial(target, (Ipv4Addr::LOCALHOST, 0).into()).await?;
        Ok(CancellableStream::new(channel.into_stream(), self.0.state.ended.clone()))
    }

    async fn dial(&self, target: Target, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
        let opened = match &target {
            Target::Tcp { host, port } => {
                let (host, port) = (host.clone(), *port);
                self.channel(None, async move |connection| connection.0.handle.channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await).await
            }
            Target::Unix(path) => {
                let path = path.to_str().ok_or_else(|| SshError::Argument { found: path.display().to_string() })?.to_owned();
                self.channel(None, async move |connection| connection.0.handle.channel_open_direct_streamlocal(path).await).await
            }
        };
        match opened {
            Ok((channel, _)) => Ok(channel),
            Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: self.host().to_owned(), address: target, reason }),
            Err(source) => Err(self.failure("open a direct forwarding channel", source)),
        }
    }

    pub async fn forward_local(&self, bind: SocketAddr, target: Target) -> Result<Forward, SshError> {
        (!self.is_closed()).then_some(()).ok_or_else(|| self.failure("open a local forward", russh::Error::Disconnect))?;
        let listening = |source| SshError::Listen { host: self.host().to_owned(), address: bind, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        let port = NonZero::new(address.port()).ok_or_else(|| listening(io::ErrorKind::AddrNotAvailable.into()))?;
        let (host, connection, ended) = (self.host().to_owned(), self.clone(), self.0.state.ended.child_token());
        let stopped = ended.clone();
        let accepting = tokio::spawn(async move {
            let relays = TaskTracker::new();
            let accepting = async {
                loop {
                    match listener.accept().await {
                        Ok((socket, peer)) => {
                            let (connection, target, stopped) = (connection.clone(), target.clone(), stopped.clone());
                            relays.spawn(async move {
                                let relaying = async {
                                    let channel = connection.dial(target, peer).await?;
                                    relay(channel, socket).await.map_err(|source| connection.failure("relay a local forward", source.into()))
                                };
                                stopped.run_until_cancelled(relaying).await.into_iter().for_each(report);
                            });
                        }
                        Err(source) if matches!(source.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset) =>
                            tracing::debug!(%address, %source, "ignored aborted local forward connection"),
                        Err(source) => break Err(source),
                    }
                }
            };
            let outcome = stopped.run_until_cancelled(accepting).await.unwrap_or(Ok::<_, io::Error>(()));
            stopped.cancel();
            drop(listener);
            relays.close();
            relays.wait().await;
            outcome
        });
        let release = async move { accepting.await.map_err(io::Error::from).flatten().map_err(|source| SshError::Listen { host, address, source }) };
        Ok(Forward::new((address, port), ended, release))
    }

    pub async fn forward_remote(&self, mut address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
        if let SocketAddr::V6(address) = &mut address {
            address.set_flowinfo(0);
        }
        let connection = self.clone();
        let bound = complete_or_release(bind(self.clone(), address, target), async move |result| {
            if let Ok((mut forward, routes)) = result {
                forward.release = None;
                report(cancel(connection, forward.address, routes).await);
            }
        });
        bound.await.map(|(forward, _)| forward)
    }
}

async fn bind(connection: Client, address: SocketAddr, target: Option<SocketAddr>) -> Result<(Forward, OwnedMutexGuard<BTreeMap<SocketAddr, Route>>), SshError> {
    let state = connection.0.state.clone();
    let mut routes = state.routes.0.clone().lock_owned().await;
    let denied = || SshError::Forward { host: connection.host().to_owned(), address };
    (!routes.contains_key(&address)).ok_or_else(denied)?;
    let invalid = |port| SshError::ForwardPort { host: connection.host().to_owned(), address, port };
    let port = match (NonZero::new(address.port()), connection.0.handle.tcpip_forward(tcp_host(address), u32::from(address.port())).await) {
        (Some(port), Ok(reported)) if reported == 0 || reported == u32::from(port.get()) => Ok(port),
        (None, Ok(port)) => u16::try_from(port).ok().and_then(NonZero::new).ok_or_else(|| invalid(port)),
        (_, Ok(port)) => Err(invalid(port)),
        (_, Err(russh::Error::RequestDenied)) => Err(denied()),
        (_, Err(source)) => Err(connection.failure("bind the remote forward", source)),
    }?;
    let mut bound = address;
    bound.set_port(port.get());
    let route = Route { target, ended: state.ended.child_token(), relays: TaskTracker::new() };
    match routes.entry(bound) {
        Entry::Occupied(_) => return Err(denied()),
        Entry::Vacant(entry) => entry.insert(route.clone()),
    };
    let releasing = async move {
        let held = connection.0.state.routes.0.clone().lock_owned().await;
        cancel(connection, bound, held).await
    };
    Ok((Forward::new((bound, port), route.ended, releasing), routes))
}

async fn cancel(connection: Client, bound: SocketAddr, mut routes: OwnedMutexGuard<BTreeMap<SocketAddr, Route>>) -> Result<(), SshError> {
    let Some(Route { ended, relays, .. }) = routes.remove(&bound) else { return Ok(()) };
    ended.cancel();
    relays.close();
    let request = connection.0.handle.cancel_tcpip_forward(tcp_host(bound), u32::from(bound.port()));
    let ((), cancelled) = tokio::join!(relays.wait(), connection.0.state.ended.run_until_cancelled(request));
    drop(routes);
    cancelled.unwrap_or(Ok(())).map_err(|source| connection.failure("cancel the remote forward", source))
}

fn tcp_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}

async fn relay(channel: Channel<Msg>, mut socket: TcpStream) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let (mut read, write) = channel.split();
    let (mut from, mut to) = socket.split();
    let writer = write.make_writer();
    let runtime = Handle::current();
    let _closing = DropGuard::new(write, |write| drop(runtime.spawn(async move { write.close().await })));
    let answered = CancellationToken::new();
    let receiving = async {
        loop {
            match read.wait().await {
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
    let sending = async {
        let mut writer = pin!(writer);
        copy_buf(&mut BufReader::with_capacity(Config::default().maximum_packet_size as usize, &mut from), &mut writer).await?;
        writer.shutdown().await?;
        answered.cancelled().await;
        Ok(())
    };
    tokio::select! {
        biased;
        received = receiving => received,
        sent = sending => sent,
    }
}

fn report(result: Result<(), SshError>) {
    if let Err(error) = result {
        tracing::warn!(%error, "SSH forwarding ended in failure");
    }
}
