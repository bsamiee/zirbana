use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelOpenFailure, ChannelStream};
use tokio::io::copy_bidirectional_with_sizes;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;

use crate::connection::{Connection, settle};
use crate::errors::SshError;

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
pub struct Forward {
    host: Arc<str>,
    address: SocketAddr,
    port: NonZero<u16>,
    listener: Listener,
}

enum Listener {
    Local { release: DropGuard, task: JoinHandle<Result<(), SshError>> },
    Remote(RemoteListener),
}

impl fmt::Debug for Forward {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Forward").field("host", &self.host).field("address", &self.address).finish_non_exhaustive() }
}

impl Forward {
    #[must_use]
    pub const fn address(&self) -> SocketAddr { self.address }

    #[must_use]
    pub const fn port(&self) -> NonZero<u16> { self.port }

    pub async fn close(self) -> Result<(), SshError> {
        match self.listener {
            Listener::Local { release, task } => {
                drop(release);
                task.await.map_err(|source| SshError::ForwardTask { host: self.host.to_string(), address: self.address, source })?
            }
            Listener::Remote(mut listener) => {
                listener.address = None;
                settle(retire(listener.connection.clone(), self.address, listener.route.clone()), async |result| report(result)).await
            }
        }
    }
}

struct RemoteListener {
    connection: Connection,
    route: Arc<Route>,
    address: Option<SocketAddr>,
    runtime: tokio::runtime::Handle,
}

impl Drop for RemoteListener {
    fn drop(&mut self) {
        if let Some(address) = self.address.take() {
            self.route.ended.cancel();
            let closing = retire(self.connection.clone(), address, self.route.clone());
            self.runtime.spawn(async move { report(closing.await) });
        }
    }
}

impl Connection {
    pub async fn direct(&self, target: Target) -> Result<ChannelStream<Msg>, SshError> { self.dial(target, (Ipv4Addr::LOCALHOST, 0).into()).await.map(Channel::into_stream) }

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

    pub async fn forward_remote(&self, address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
        settle(bind(self.clone(), address, target), async |result| {
            if let Ok(forward) = result {
                report(forward.close().await);
            }
        })
        .await
    }

    async fn dial(&self, target: Target, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
        let opened = match &target {
            Target::Tcp { host, port } => {
                let (host, port) = (host.clone(), *port);
                self.channel((), async move |connection| connection.handle().channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await).await
            }
            Target::Unix(path) => {
                let path = path.to_str().ok_or_else(|| SshError::StreamPath { path: path.clone() })?.to_owned();
                self.channel((), async move |connection| connection.handle().channel_open_direct_streamlocal(path).await).await
            }
        };
        match opened {
            Ok((channel, ())) => Ok(channel),
            Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: self.host().to_owned(), address: target, reason }),
            Err(source) => Err(self.failure("open a direct forwarding channel", source)),
        }
    }
}

#[derive(Default)]
pub(crate) struct Routes {
    serial: tokio::sync::Mutex<()>,
    table: Mutex<Addresses>,
}

#[derive(Default)]
struct Addresses {
    bound: BTreeMap<SocketAddr, Arc<Route>>,
    pending: Option<Arc<Route>>,
}

struct Route {
    bind: SocketAddr,
    target: Option<SocketAddr>,
    address: OnceLock<SocketAddr>,
    ready: CancellationToken,
    ended: CancellationToken,
    relays: TaskTracker,
}

impl Routes {
    pub(crate) fn incoming(&self, host: &str, port: u32, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let Some(incoming) = u16::try_from(port).ok().filter(|&port| port != 0).map(|port| addresses(host, port)) else { return };
        let table = self.table.lock();
        let mut candidates = incoming.iter().flatten().filter_map(|address| table.bound.get(address));
        let route = match (candidates.next(), candidates.next()) {
            (Some(route), None) => Some(route),
            (None, _) => {
                let mut any = incoming.iter().flatten().filter_map(|address| table.bound.get(&wildcard(*address)));
                match (any.next(), any.next()) {
                    (Some(route), None) => Some(route),
                    (None, _) => table.pending.as_ref().filter(|route| incoming.iter().flatten().any(|candidate| accepts(route.bind, *candidate))),
                    (Some(_), Some(_)) => None,
                }
            }
            (Some(_), Some(_)) => None,
        };
        if let Some(route) = route
            && let Some(target) = route.target
            && !route.ended.is_cancelled()
        {
            let active = route.clone();
            route.relays.spawn(async move {
                let outcome = active
                    .ended
                    .run_until_cancelled(async {
                        active.ready.cancelled().await;
                        match active.address.get() {
                            Some(bound) if incoming.iter().flatten().any(|candidate| bound.port() == candidate.port() && accepts(*bound, *candidate)) => {
                                match TcpStream::connect(target).await.and_then(|socket| socket.set_nodelay(true).map(|()| socket)) {
                                    Ok(socket) => {
                                        reply.accept().await;
                                        relay(channel, socket).await
                                    }
                                    Err(error) => {
                                        reply.reject(ChannelOpenFailure::ConnectFailed).await;
                                        Err(error)
                                    }
                                }
                            }
                            _ => {
                                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                                Ok(())
                            }
                        }
                    })
                    .await;
                if let Some(Err(error)) = outcome {
                    tracing::warn!(%target, %error, "could not relay a remote SSH forward");
                }
            });
        }
    }
}

async fn bind(connection: Connection, address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
    let routes = connection.routes();
    let serial = routes.serial.lock().await;
    let route = Arc::new(Route { bind: address, target, address: OnceLock::new(), ready: CancellationToken::new(), ended: connection.ended().child_token(), relays: TaskTracker::new() });
    let denied = || SshError::Forward { host: connection.host().to_owned(), address };
    match address.port() {
        0 => routes.table.lock().pending = Some(route.clone()),
        _ => match routes.table.lock().bound.entry(address) {
            Entry::Occupied(_) => return Err(denied()),
            Entry::Vacant(entry) => drop(entry.insert(route.clone())),
        },
    }
    let issued = connection.handle().tcpip_forward(tcp_host(address), u32::from(address.port())).await;
    let actual = match (NonZero::new(address.port()), issued) {
        (Some(port), Ok(reported)) if reported == 0 || reported == u32::from(port.get()) => Ok(port),
        (None, Ok(port)) => u16::try_from(port).ok().and_then(NonZero::new).ok_or_else(|| SshError::BoundPort { host: connection.host().to_owned(), address, port }),
        (_, Ok(port)) => Err(SshError::BoundPort { host: connection.host().to_owned(), address, port }),
        (_, Err(russh::Error::RequestDenied)) => Err(denied()),
        (_, Err(source)) => Err(connection.failure("bind the remote forward", source)),
    };
    let bound = {
        let mut table = routes.table.lock();
        drop(table.pending.take());
        actual
            .and_then(|port| {
                let mut bound = address;
                bound.set_port(port.get());
                match table.bound.entry(bound) {
                    Entry::Vacant(entry) => {
                        entry.insert(route.clone());
                        Ok((bound, port))
                    }
                    Entry::Occupied(entry) if Arc::ptr_eq(entry.get(), &route) => Ok((bound, port)),
                    Entry::Occupied(_) => Err(denied()),
                }
            })
            .inspect_err(|_| {
                remove_route(&mut table, address, &route);
            })
    };
    drop(serial);
    match bound {
        Ok((resolved, port)) => {
            route.address.get_or_init(|| resolved);
            route.ready.cancel();
            let host = connection.host().into();
            Ok(Forward { host, address: resolved, port, listener: Listener::Remote(RemoteListener { connection, route, address: Some(resolved), runtime: tokio::runtime::Handle::current() }) })
        }
        Err(error) => {
            route.ended.cancel();
            route.relays.close();
            route.relays.wait().await;
            Err(error)
        }
    }
}

async fn retire(connection: Connection, address: SocketAddr, route: Arc<Route>) -> Result<(), SshError> {
    route.ended.cancel();
    let routes = connection.routes();
    let _serial = routes.serial.lock().await;
    let removed = remove_route(&mut routes.table.lock(), address, &route);
    route.relays.close();
    let ((), outcome) = tokio::join!(route.relays.wait(), async {
        if removed && !connection.is_closed() {
            tokio::select! {
                biased;
                () = connection.ended().cancelled() => Ok(()),
                release = connection.handle().cancel_tcpip_forward(tcp_host(address), u32::from(address.port())) => release.map_err(|source| connection.failure("cancel the remote forward", source)),
            }
        } else {
            Ok(())
        }
    });
    outcome
}

fn remove_route(table: &mut Addresses, address: SocketAddr, route: &Arc<Route>) -> bool {
    match table.bound.entry(address) {
        Entry::Occupied(entry) if Arc::ptr_eq(entry.get(), route) => {
            entry.remove();
            true
        }
        Entry::Occupied(_) | Entry::Vacant(_) => false,
    }
}

fn addresses(host: &str, port: u16) -> [Option<SocketAddr>; 2] {
    match host {
        "localhost" => [Some((Ipv4Addr::LOCALHOST, port).into()), Some((Ipv6Addr::LOCALHOST, port).into())],
        value => [value.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, port)).or_else(|| format!("[{value}]:{port}").parse().ok()), None],
    }
}

fn accepts(bound: SocketAddr, actual: SocketAddr) -> bool {
    match (bound, actual) {
        (SocketAddr::V4(expected), SocketAddr::V4(observed)) => expected.ip().is_unspecified() || expected.ip() == observed.ip(),
        (SocketAddr::V6(expected), SocketAddr::V6(observed)) => expected.ip().is_unspecified() || (expected.ip() == observed.ip() && expected.scope_id() == observed.scope_id()),
        (SocketAddr::V4(_), SocketAddr::V6(_)) | (SocketAddr::V6(_), SocketAddr::V4(_)) => false,
    }
}

fn wildcard(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, address.port()).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, address.port()).into(),
    }
}

fn tcp_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}

async fn relay(channel: Channel<Msg>, mut socket: TcpStream) -> io::Result<()> {
    let mut stream = channel.into_stream();
    let packet = Config::default().maximum_packet_size as usize;
    copy_bidirectional_with_sizes(&mut stream, &mut socket, packet, packet).await.map(drop)
}

fn report(result: Result<(), SshError>) {
    if let Err(error) = result {
        tracing::warn!(%error, "SSH forwarding ended in failure");
    }
}
