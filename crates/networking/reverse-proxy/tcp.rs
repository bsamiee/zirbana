use core::{net::SocketAddr, time::Duration};
use std::io;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Upstream {
    Awaited,
    At(SocketAddr),
    Gone,
}

struct Refusals {
    upstream: watch::Receiver<Upstream>,
    outage: Option<Outage>,
}

#[derive(Clone, Copy)]
struct Outage {
    since: Instant,
    last: Instant,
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
            match current {
                Upstream::Awaited => upstream.changed().await.ok()?,
                Upstream::At(address) => tokio::select! {
                    connection = self.dial(address) => break connection,
                    Ok(()) = upstream.changed() => (),
                },
                Upstream::Gone => break None,
            }
        }
    }

    async fn dial(&self, address: SocketAddr) -> Option<TcpStream> {
        const RETRY_INTERVAL: Duration = Duration::from_millis(50);
        loop {
            match TcpStream::connect(address).await {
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
    let accepted = listeners.into_iter().map(|bound| Box::pin(stream::unfold(bound, async |listener| Some((accept(&listener).await, listener)))));
    let relayed = stream::select_all(accepted).for_each_concurrent(None, async |client| {
        dialer.relay(client).await.unwrap_or_else(|error| tracing::debug!(%error, "a forwarded connection ended early"));
    });
    relayed.await;
}

async fn accept(listener: &TcpListener) -> TcpStream {
    loop {
        match listener.accept().await {
            Ok((client, _)) => break client,
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => (),
            Err(error) => {
                tracing::warn!(%error, "could not accept a connection to forward");
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
