use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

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
    bound: Option<Bound>,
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

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Bound {
    host: String,
    port: u32,
}

#[derive(Default)]
pub(crate) struct Routes {
    serial: tokio::sync::Mutex<()>,
    table: Mutex<BTreeMap<Bound, Arc<Route>>>,
}

struct Route {
    target: Option<SocketAddr>,
    ended: CancellationToken,
    relays: TaskTracker,
}

impl Routes {
    pub(crate) fn incoming(&self, host: &str, port: u32, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let route = {
            let table = self.table.lock();
            let [exact, binding] = [port, 0].map(|port| table.get(&Bound { host: host.to_owned(), port }));
            let mut same_port = table.iter().filter(|(bound, _)| bound.port == port);
            let only = same_port.next().filter(|_| same_port.next().is_none()).map(|(_, route)| route);
            exact.or(only).or(binding).cloned()
        };
        let Some((route, target)) = route.and_then(|route| route.target.map(|target| (route, target))) else { return };
        let ended = route.ended.clone();
        route.relays.spawn(async move {
            let relaying = ended.run_until_cancelled(async {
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
            });
            if let Some(Err(error)) = relaying.await {
                tracing::warn!(%target, %error, "could not relay a remote SSH forward");
            }
        });
    }

    fn remove(&self, bound: &Bound, route: &Arc<Route>) -> bool {
        let mut table = self.table.lock();
        let held = table.get(bound).is_some_and(|held| Arc::ptr_eq(held, route));
        held && table.remove(bound).is_some()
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
    const REPLY: &str = "read the bound port";
    let routes = connection.routes();
    let _serial = routes.serial.lock().await;
    let route = Arc::new(Route { target, ended: connection.ended().child_token(), relays: TaskTracker::new() });
    let denied = || SshError::Forward { host: connection.host().to_owned(), address };
    let requested = Bound { host: tcp_host(address), port: address.port().into() };
    match routes.table.lock().entry(requested.clone()) {
        Entry::Occupied(_) => return Err(denied()),
        Entry::Vacant(entry) => drop(entry.insert(route.clone())),
    }
    let assigned = match connection.handle().tcpip_forward(requested.host.as_str(), requested.port).await {
        Ok(reported) => u16::try_from(reported.max(requested.port)).ok().and_then(NonZero::new).ok_or_else(|| connection.failure(REPLY, russh::Error::Inconsistent)),
        Err(russh::Error::RequestDenied) => Err(denied()),
        Err(source) => Err(connection.failure("bind the remote forward", source)),
    };
    let settled = assigned.and_then(|port| {
        let bound = Bound { port: NonZero::<u32>::from(port).get(), ..requested.clone() };
        routes.remove(&requested, &route);
        match routes.table.lock().entry(bound.clone()) {
            Entry::Occupied(_) => Err(denied()),
            Entry::Vacant(entry) => {
                entry.insert(route.clone());
                Ok((port, bound))
            }
        }
    });
    match settled {
        Ok((port, bound)) => {
            let (host, runtime) = (connection.host().into(), tokio::runtime::Handle::current());
            let address = SocketAddr::new(address.ip(), port.get());
            Ok(Forward { host, address, port, listener: Listener::Remote(RemoteListener { connection: connection.clone(), route, bound: Some(bound), runtime }) })
        }
        Err(error) => {
            routes.remove(&requested, &route);
            route.ended.cancel();
            route.relays.close();
            route.relays.wait().await;
            Err(error)
        }
    }
}

async fn cancel_forward(connection: Client, bound: Bound, route: Arc<Route>) -> Result<(), SshError> {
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
            release = connection.handle().cancel_tcpip_forward(bound.host.as_str(), bound.port) => release.map_err(|source| connection.failure("cancel the remote forward", source)),
        }
    };
    let ((), outcome) = tokio::join!(route.relays.wait(), cancelling);
    outcome
}
