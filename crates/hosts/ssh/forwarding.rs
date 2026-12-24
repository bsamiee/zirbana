use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::Pin;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use russh::client::{ChannelOpenHandle, Config, Msg};
use russh::{Channel, ChannelOpenFailure, ChannelStream};
use tokio::io::copy_bidirectional_with_sizes;
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::SetOnce;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::client::{Client, complete_or_release};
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
pub struct Forward {
    address: SocketAddr,
    port: NonZero<u16>,
    ended: CancellationToken,
    release: Option<Pin<Box<dyn Future<Output = Result<(), SshError>> + Send + Sync>>>,
    runtime: Handle,
}

impl fmt::Debug for Forward {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Forward").field("address", &self.address).finish_non_exhaustive() }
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

#[derive(Default)]
pub(crate) struct Routes {
    serial: tokio::sync::Mutex<()>,
    table: Mutex<BTreeMap<SocketAddr, Arc<Route>>>,
}

struct Route {
    target: Option<SocketAddr>,
    port: SetOnce<NonZero<u16>>,
    ended: CancellationToken,
    relays: TaskTracker,
}

impl Routes {
    pub(crate) fn incoming(&self, host: &str, port: u32, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let Some(port) = u16::try_from(port).ok().filter(|port| *port > 0) else { return };
        let hosts = match host {
            "localhost" => vec![(Ipv4Addr::LOCALHOST, port).into(), (Ipv6Addr::LOCALHOST, port).into()],
            host => host.parse::<IpAddr>().map(|ip| (ip, port).into()).or_else(|_| format!("[{host}]:{port}").parse::<SocketAddr>()).into_iter().collect::<Vec<_>>(),
        };
        let table = self.table.lock();
        let matching = table.iter().filter_map(|(bound, route)| {
            let exact = hosts.iter().any(|reached| *reached == with_port(*bound, port));
            let any = hosts.iter().any(|reached| bound.ip().is_unspecified() && reached.is_ipv4() == bound.is_ipv4());
            ((exact || any) && [0, port].contains(&bound.port())).then_some(((bound.port() == 0, !exact), route))
        });
        let mut matching = matching.collect::<Vec<_>>();
        matching.sort_by_key(|(rank, _)| *rank);
        let route = match matching.as_slice() {
            [(best, route), rest @ ..] if rest.first().is_none_or(|(next, _)| next != best) => Arc::clone(route),
            _ => return,
        };
        let Some(target) = route.target.filter(|_| !route.ended.is_cancelled()) else { return };
        route.relays.clone().spawn(async move {
            let relaying = async {
                if route.port.wait().await.get() != port {
                    return Ok(());
                }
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
            if let Some(Err(error)) = route.ended.run_until_cancelled(relaying).await {
                tracing::warn!(%target, %error, "could not relay a remote SSH forward");
            }
        });
    }

    fn insert(&self, bound: SocketAddr, route: &Arc<Route>) -> bool {
        match self.table.lock().entry(bound) {
            Entry::Occupied(_) => false,
            Entry::Vacant(entry) => {
                entry.insert(route.clone());
                true
            }
        }
    }

    fn remove(&self, bound: &SocketAddr, route: &Arc<Route>) -> bool {
        let mut table = self.table.lock();
        let held = table.get(bound).is_some_and(|held| Arc::ptr_eq(held, route));
        held && table.remove(bound).is_some()
    }
}

impl Route {
    async fn end(&self) {
        self.ended.cancel();
        self.relays.close();
        self.relays.wait().await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn direct(&self, target: Target) -> Result<ChannelStream<Msg>, SshError> { self.dial(target, (Ipv4Addr::LOCALHOST, 0).into()).await.map(Channel::into_stream) }

    async fn dial(&self, target: Target, peer: SocketAddr) -> Result<Channel<Msg>, SshError> {
        let opened = match &target {
            Target::Tcp { host, port } => {
                let (host, port) = (host.clone(), *port);
                self.channel((), async move |connection| connection.0.handle.channel_open_direct_tcpip(host.as_ref(), u32::from(port), tcp_host(peer), u32::from(peer.port())).await).await
            }
            Target::Unix(path) => {
                let path = path.to_str().ok_or_else(|| SshError::Argument { found: path.display().to_string() })?.to_owned();
                self.channel((), async move |connection| connection.0.handle.channel_open_direct_streamlocal(path).await).await
            }
        };
        match opened {
            Ok((channel, ())) => Ok(channel),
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
        complete_or_release(bind(self.clone(), address, target), async |result| {
            if let Ok(forward) = result {
                report(forward.close().await);
            }
        })
        .await
    }
}

async fn bind(connection: Client, address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
    let state = &connection.0.state;
    let _serial = state.routes.serial.lock().await;
    let route = Arc::new(Route { target, port: SetOnce::new(), ended: state.ended.child_token(), relays: TaskTracker::new() });
    let denied = || SshError::Forward { host: connection.host().to_owned(), address };
    state.routes.insert(address, &route).ok_or_else(denied)?;
    let invalid = |port| SshError::ForwardPort { host: connection.host().to_owned(), address, port };
    let assigned = match (NonZero::new(address.port()), connection.0.handle.tcpip_forward(tcp_host(address), u32::from(address.port())).await) {
        (Some(port), Ok(reported)) if reported == 0 || reported == u32::from(port.get()) => Ok(port),
        (None, Ok(port)) => u16::try_from(port).ok().and_then(NonZero::new).ok_or_else(|| invalid(port)),
        (_, Ok(port)) => Err(invalid(port)),
        (_, Err(russh::Error::RequestDenied)) => Err(denied()),
        (_, Err(source)) => Err(connection.failure("bind the remote forward", source)),
    };
    let settled = assigned.and_then(|port| {
        let bound = with_port(address, port.get());
        (bound == address || state.routes.insert(bound, &route)).then_some((bound, port)).ok_or_else(denied)
    });
    if !matches!(settled, Ok((bound, _)) if bound == address) {
        state.routes.remove(&address, &route);
    }
    match settled {
        Ok((bound, port)) => {
            route.port.set(port).unwrap_or_default();
            Ok(Forward::new((bound, port), route.ended.clone(), cancel(connection.clone(), bound, route)))
        }
        Err(error) => {
            route.end().await;
            Err(error)
        }
    }
}

async fn cancel(connection: Client, bound: SocketAddr, route: Arc<Route>) -> Result<(), SshError> {
    let state = &connection.0.state;
    let _serial = state.routes.serial.lock().await;
    if !state.routes.remove(&bound, &route) {
        route.end().await;
        return Ok(());
    }
    let cancelling = async {
        let request = connection.0.handle.cancel_tcpip_forward(tcp_host(bound), u32::from(bound.port()));
        match state.ended.run_until_cancelled(request).await {
            Some(Err(source)) => Err(connection.failure("cancel the remote forward", source)),
            Some(Ok(())) | None => Ok(()),
        }
    };
    let ((), outcome) = tokio::join!(route.end(), cancelling);
    outcome
}

const fn with_port(mut address: SocketAddr, port: u16) -> SocketAddr {
    address.set_port(port);
    address
}

fn tcp_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(ipv6) if ipv6.scope_id() > 0 => format!("{}%{}", ipv6.ip(), ipv6.scope_id()),
        _ => address.ip().to_string(),
    }
}

async fn relay(channel: Channel<Msg>, mut socket: TcpStream) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let mut stream = channel.into_stream();
    let packet = Config::default().maximum_packet_size as usize;
    copy_bidirectional_with_sizes(&mut stream, &mut socket, packet, packet).await.map(drop)
}

fn report(result: Result<(), SshError>) {
    if let Err(error) = result {
        tracing::warn!(%error, "SSH forwarding ended in failure");
    }
}
