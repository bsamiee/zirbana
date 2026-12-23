use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use russh::client::{ChannelOpenHandle, Msg};
use russh::{Channel, ChannelOpenFailure};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::{Forward, Listener, relay, report, tcp_host};
use crate::client::{Client, complete_or_release};
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct RemoteListener {
    connection: Client,
    route: Arc<Route>,
    address: Option<SocketAddr>,
    runtime: tokio::runtime::Handle,
}

impl RemoteListener {
    pub(super) async fn close(mut self, address: SocketAddr) -> Result<(), SshError> {
        self.address = None;
        complete_or_release(cancel_forward(self.connection.clone(), address, self.route.clone()), async |result| report(result)).await
    }
}

impl Drop for RemoteListener {
    fn drop(&mut self) {
        if let Some(address) = self.address.take() {
            self.route.ended.cancel();
            let closing = cancel_forward(self.connection.clone(), address, self.route.clone());
            self.runtime.spawn(async move { report(closing.await) });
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn forward_remote(&self, address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
        complete_or_release(bind(self.clone(), address, target), async |result| {
            if let Ok(forward) = result {
                report(forward.close().await);
            }
        })
        .await
    }
}

async fn bind(connection: Client, address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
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

async fn cancel_forward(connection: Client, address: SocketAddr, route: Arc<Route>) -> Result<(), SshError> {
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
