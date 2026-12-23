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
    bound: Option<SocketAddr>,
    runtime: tokio::runtime::Handle,
}

impl RemoteListener {
    pub(super) async fn close(mut self) -> Result<(), SshError> {
        match self.bound.take() {
            Some(bound) => complete_or_release(cancel_forward(self.connection.clone(), bound, self.route.clone()), async |result| report(result)).await,
            None => Ok(()),
        }
    }
}

impl Drop for RemoteListener {
    fn drop(&mut self) {
        if let Some(bound) = self.bound.take() {
            self.route.ended.cancel();
            let closing = cancel_forward(self.connection.clone(), bound, self.route.clone());
            self.runtime.spawn(async move { report(closing.await) });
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
    port: OnceLock<NonZero<u16>>,
    ready: CancellationToken,
    ended: CancellationToken,
    relays: TaskTracker,
}

impl Routes {
    pub(crate) fn incoming(&self, host: &str, port: u32, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let Some(port) = u16::try_from(port).ok().and_then(NonZero::new) else { return };
        let table = self.table.lock();
        let candidates = addresses(host, port.get());
        let choices = candidates.iter().flatten().flat_map(|&exact| {
            let any = match exact {
                SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, port.get())),
                SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, port.get())),
            };
            [exact, any, binder(exact), binder(any)].into_iter().enumerate()
        });
        let mut compatible = choices.filter_map(|(rank, address)| table.get(&address).map(|route| (rank, route)));
        let Some((rank, route)) = compatible.clone().min_by_key(|(rank, _)| *rank) else { return };
        let unique = !compatible.any(|(other, candidate)| other == rank && !Arc::ptr_eq(candidate, route));
        let Some(target) = route.target.filter(|_| unique && !route.ended.is_cancelled()) else { return };
        let active = route.clone();
        route.relays.spawn(async move {
            let relaying = active.ended.run_until_cancelled(async {
                active.ready.cancelled().await;
                let socket = match active.port.get() {
                    Some(assigned) if *assigned == port => TcpStream::connect(target).await.and_then(|socket| socket.set_nodelay(true).map(|()| socket)).map(Some),
                    Some(_) | None => Ok(None),
                };
                match socket {
                    Ok(Some(socket)) => {
                        reply.accept().await;
                        relay(channel, socket).await
                    }
                    Ok(None) => Ok(()),
                    Err(error) => {
                        reply.reject(ChannelOpenFailure::ConnectFailed).await;
                        Err(error)
                    }
                }
            });
            if let Some(Err(error)) = relaying.await {
                tracing::warn!(%target, %error, "could not relay a remote SSH forward");
            }
        });
    }

    fn remove(&self, bound: &SocketAddr, route: &Arc<Route>) -> bool {
        let mut table = self.table.lock();
        let held = table.get(bound).is_some_and(|held| Arc::ptr_eq(held, route));
        held && table.remove(bound).is_some()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn forward_remote(&self, address: SocketAddr, target: Option<SocketAddr>) -> Result<Forward, SshError> {
        let mut address = address;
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
    let routes = connection.routes();
    let _serial = routes.serial.lock().await;
    let route = Arc::new(Route { target, port: OnceLock::new(), ready: CancellationToken::new(), ended: connection.ended().child_token(), relays: TaskTracker::new() });
    let denied = || SshError::Forward { host: connection.host().to_owned(), address };
    match routes.table.lock().entry(address) {
        Entry::Occupied(_) => return Err(denied()),
        Entry::Vacant(entry) => drop(entry.insert(route.clone())),
    }
    let invalid = |port| SshError::ForwardPort { host: connection.host().to_owned(), address, port };
    let issued = connection.handle().tcpip_forward(tcp_host(address), u32::from(address.port())).await;
    let assigned = match (NonZero::new(address.port()), issued) {
        (Some(port), Ok(reported)) if reported == 0 || reported == u32::from(port.get()) => Ok(port),
        (None, Ok(port)) => u16::try_from(port).ok().and_then(NonZero::new).ok_or_else(|| invalid(port)),
        (_, Ok(port)) => Err(invalid(port)),
        (_, Err(russh::Error::RequestDenied)) => Err(denied()),
        (_, Err(source)) => Err(connection.failure("bind the remote forward", source)),
    };
    let settled = match (assigned, address.port()) {
        (Ok(port), 0) => {
            let mut bound = address;
            bound.set_port(port.get());
            let mut table = routes.table.lock();
            table.remove(&address);
            match table.entry(bound) {
                Entry::Occupied(_) => Err(denied()),
                Entry::Vacant(entry) => {
                    entry.insert(route.clone());
                    Ok((port, bound))
                }
            }
        }
        (Ok(port), _) => Ok((port, address)),
        (Err(error), _) => Err(error),
    };
    match settled {
        Ok((port, bound)) => {
            route.port.get_or_init(|| port);
            route.ready.cancel();
            let (host, runtime) = (connection.host().into(), tokio::runtime::Handle::current());
            Ok(Forward { host, address: bound, port, listener: Listener::Remote(RemoteListener { connection: connection.clone(), route, bound: Some(bound), runtime }) })
        }
        Err(error) => {
            routes.remove(&address, &route);
            route.ended.cancel();
            route.relays.close();
            route.relays.wait().await;
            Err(error)
        }
    }
}

async fn cancel_forward(connection: Client, bound: SocketAddr, route: Arc<Route>) -> Result<(), SshError> {
    route.ended.cancel();
    let routes = connection.routes();
    let _serial = routes.serial.lock().await;
    let removed = routes.remove(&bound, &route);
    route.relays.close();
    let cancelling = async {
        if !removed {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = connection.ended().cancelled() => Ok(()),
            release = connection.handle().cancel_tcpip_forward(tcp_host(bound), u32::from(bound.port())) => release.map_err(|source| connection.failure("cancel the remote forward", source)),
        }
    };
    let ((), outcome) = tokio::join!(route.relays.wait(), cancelling);
    outcome
}

const fn binder(mut address: SocketAddr) -> SocketAddr {
    address.set_port(0);
    address
}

fn addresses(host: &str, port: u16) -> [Option<SocketAddr>; 2] {
    match host {
        "localhost" => [Some((Ipv4Addr::LOCALHOST, port).into()), Some((Ipv6Addr::LOCALHOST, port).into())],
        value => [value.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, port)).or_else(|| format!("[{value}]:{port}").parse().ok()), None],
    }
}
