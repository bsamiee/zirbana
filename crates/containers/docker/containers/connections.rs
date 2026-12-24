use core::iter;
#[cfg(feature = "ssh")]
use core::net::Ipv4Addr;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use futures::{StreamExt, stream};
use procfs_core::net::{TcpNetEntries, TcpNetEntry, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};
use tokio::time::{Instant, timeout};
use zirbana_registry::{PinnedImage, RegistryError};

#[cfg(feature = "ssh")]
use crate::client::Host;
use crate::client::{Docker, pauses, within};
use crate::containers::temporary::Temporary;
use crate::containers::{is_running, labels};
use crate::errors::DockerError;
use crate::expiry::helper_labels;
use crate::projects::{Label, Namespace, Project};

static_toml::static_toml! {
    #[static_toml(auto_doc = false)]
    pub(crate) const IMAGES = include_toml!("images.toml");
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HELPER]

pub fn probe_image() -> Result<PinnedImage, RegistryError> { PinnedImage::parse(IMAGES.curl) }

pub(super) fn dial(address: IpAddr, port: u16, limit: Duration) -> Vec<String> { ["nc", "-z", "-w", &seconds(limit), &address.to_string(), &port.to_string()].map(str::to_owned).into() }

pub(super) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

impl Docker {
    pub(crate) async fn network_helper(&self, namespace: &Namespace, network: String, left: Duration) -> Result<Temporary, DockerError> {
        let body = ContainerCreateBody {
            image: Some(self.acquire(&probe_image()?, None).await?.id.to_string()),
            entrypoint: Some(vec!["sleep".to_owned()]),
            cmd: Some(vec![seconds(left)]),
            labels: Some(helper_labels(namespace, left)?),
            host_config: Some(HostConfig { auto_remove: Some(true), network_mode: Some(network), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let helper = Temporary::create(self, body, None).await?;
        match self.launch(helper.id()).await {
            Ok(_) => Ok(helper),
            Err(failure) => DockerError::cleaned(Err(failure), helper.close().await),
        }
    }
}

// --- [REACHABILITY]

impl Docker {
    pub async fn reachable(&self, project: &Project, endpoints: &BTreeSet<SocketAddr>, bound: NonZero<usize>, window: Duration) -> Result<BTreeMap<SocketAddr, Result<(), DockerError>>, DockerError> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let helper = self.network_helper(&project.namespace, project.network().name, window.saturating_mul(2)).await?;
        let reached = self.reachable_from(helper.id(), endpoints, bound, window).await;
        helper.close().await.map(|()| reached)
    }

    pub async fn reachable_from(&self, container: &str, endpoints: &BTreeSet<SocketAddr>, bound: NonZero<usize>, window: Duration) -> BTreeMap<SocketAddr, Result<(), DockerError>> {
        let deadline = Instant::now() + window;
        stream::iter(endpoints.iter().copied())
            .map(async |end| {
                let left = deadline.saturating_duration_since(Instant::now());
                let config = ExecConfig { cmd: Some(dial(end.ip(), end.port(), left)), ..ExecConfig::default() };
                (end, within(left, &end.to_string(), self.output(container, config)).await.map(drop))
            })
            .buffer_unordered(bound.get())
            .collect()
            .await
    }
}

// --- [CONNECTIONS]

impl Docker {
    pub async fn with_loopback<T, E: From<DockerError>>(&self, port: NonZero<u16>, run: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, E> {
        #[cfg(feature = "ssh")]
        if let Host::Ssh(connection) = self.host() {
            let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
            let forward = connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), target.into()).await.map_err(DockerError::from)?;
            let result = run(forward.port()).await;
            return match (result, forward.close().await.map_err(DockerError::from)) {
                (Ok(_), Err(error)) => Err(error.into()),
                (result, closed) => {
                    closed.unwrap_or_else(|error| tracing::warn!(%error, "could not close the forwarded port"));
                    result
                }
            };
        }
        run(port).await
    }

    pub async fn tcp_peers(&self, container: &str) -> Result<BTreeSet<SocketAddr>, DockerError> {
        let sockets = self.tcp_sockets(container).await?.into_iter().filter(|socket| socket.state == TcpState::Established);
        Ok(sockets.map(|socket| SocketAddr::new(socket.remote_address.ip().to_canonical(), socket.remote_address.port())).collect())
    }

    async fn tcp_sockets(&self, container: &str) -> Result<Vec<TcpNetEntry>, DockerError> {
        const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 0, page_size: 0, is_little_endian: cfg!(target_endian = "little") };
        let command = ["sh", "-c", "cat /proc/net/tcp*"].map(str::to_owned).into();
        let tables = String::from_utf8_lossy_owned(self.output(container, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?);
        let rows = iter::once("").chain(tables.lines().filter(|row| !row.contains("local_address"))).flat_map(|row| [row, "\n"]).collect::<String>();
        let TcpNetEntries(sockets) = TcpNetEntries::from_buf_read(rows.as_bytes(), &SYSTEM).map_err(|source| DockerError::malformed(format!("TCP socket table of container {container}"), source))?;
        Ok(sockets)
    }

    pub(crate) async fn withdraw(&self, project: &Project, container: &str) -> Result<(), DockerError> {
        let held = self.container(container).await?.filter(is_running);
        let within = held.as_ref().and_then(|held| project.label(labels(held), Label::Drain)?.parse().ok()).map_or(Duration::ZERO, Duration::from_millis);
        if !within.is_zero()
            && let Err(error) = self.drained(&project.namespace, container, within).await
        {
            tracing::warn!(container, %error, "could not watch the connections of a leaving container");
        }
        self.stop(container).await
    }

    async fn drained(&self, namespace: &Namespace, container: &str, within: Duration) -> Result<(), DockerError> {
        let helper = self.network_helper(namespace, format!("container:{container}"), within.saturating_mul(2)).await?;
        let idle = timeout(within, async {
            let mut pauses = pin!(pauses(Duration::from_millis(200), stream::pending::<()>()));
            loop {
                let sockets = self.tcp_sockets(helper.id()).await?;
                let listening = sockets.iter().filter(|socket| socket.state == TcpState::Listen).map(|socket| socket.local_address.port()).collect::<BTreeSet<_>>();
                if !sockets.iter().any(|socket| socket.state == TcpState::Established && listening.contains(&socket.local_address.port())) {
                    break Ok(());
                }
                pauses.next().await;
            }
        });
        DockerError::cleaned(idle.await.unwrap_or(Ok(())), helper.close().await)
    }
}
