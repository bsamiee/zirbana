use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::io;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Upstream {
    Awaited,
    At(SocketAddr),
    Local(NonZero<u16>),
    #[default]
    Gone,
}

#[derive(Clone, Copy)]
struct Outage {
    since: Instant,
    last: Instant,
}

struct Refusals {
    upstream: watch::Receiver<Upstream>,
    outage: Option<Outage>,
}

impl Refusals {
    fn record(&mut self, patience: Duration) -> Duration {
        let (now, is_other) = (Instant::now(), self.upstream.borrow_and_update().has_changed());
        let ongoing = self.outage.filter(|outage| !is_other && now.duration_since(outage.last) < patience);
        let since = ongoing.map_or(now, |outage| outage.since);
        self.outage = Some(Outage { since, last: now });
        now.duration_since(since)
    }
}

struct Dialer {
    upstream: watch::Receiver<Upstream>,
    patience: Duration,
    refusals: Mutex<Refusals>,
}

impl Dialer {
    async fn relay(&self, mut client: TcpStream) -> io::Result<()> {
        let Ok(Some(mut server)) = timeout(self.patience, self.connect()).await else { return Ok(()) };
        client.set_nodelay(true)?;
        server.set_nodelay(true)?;
        copy_bidirectional(&mut client, &mut server).await.map(drop)
    }

    async fn connect(&self) -> Option<TcpStream> {
        let mut upstream = self.upstream.clone();
        loop {
            let current = *upstream.borrow_and_update();
            let addresses = match current {
                Upstream::Awaited => {
                    upstream.changed().await.ok()?;
                    continue;
                }
                Upstream::At(address) => vec![address],
                Upstream::Local(port) => [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()].map(|address| SocketAddr::new(address, port.get())).to_vec(),
                Upstream::Gone => break None,
            };
            tokio::select! {
                connection = self.dial(&addresses) => break connection,
                Ok(()) = upstream.changed() => (),
            }
        }
    }

    async fn dial(&self, addresses: &[SocketAddr]) -> Option<TcpStream> {
        const RETRY_INTERVAL: Duration = Duration::from_millis(50);
        loop {
            match TcpStream::connect(addresses).await {
                Ok(server) => {
                    self.refusals.lock().outage = None;
                    break Some(server);
                }
                Err(_) if self.refusals.lock().record(self.patience) >= self.patience => break None,
                Err(_) => sleep(RETRY_INTERVAL).await,
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn forward(listeners: impl IntoIterator<Item = TcpListener>, upstream: &watch::Receiver<Upstream>, patience: Duration) {
    let dialer = Dialer { upstream: upstream.clone(), patience, refusals: Mutex::new(Refusals { upstream: upstream.clone(), outage: None }) };
    let accepted = stream::select_all(listeners.into_iter().map(|bound| stream::poll_fn(move |context| bound.poll_accept(context).map(Some))));
    let clients = accepted.filter_map(async |accepted| match accepted {
        Ok((client, _)) => Some(client),
        Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => None,
        Err(error) => {
            tracing::warn!(%error, "could not accept a connection to forward");
            sleep(Duration::from_secs(1)).await;
            None
        }
    });
    let relayed = clients.for_each_concurrent(None, async |client| {
        dialer.relay(client).await.unwrap_or_else(|error| tracing::debug!(%error, "a forwarded connection ended early"));
    });
    relayed.await;
}
