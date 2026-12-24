use core::iter;
#[cfg(feature = "ssh")]
use core::net::Ipv4Addr;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, EndpointSettings, ExecConfig, HostConfig};
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use procfs_core::net::{TcpNetEntries, TcpNetEntry, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};
use serde_json::Value;
use tokio::time::{Instant, timeout};

use crate::client::{Docker, Host, pauses, within};
use crate::containers::exec::Limits;
use crate::containers::helpers::{HelperContainer, IMAGES};
use crate::containers::{is_running, labels};
use crate::errors::{DockerError, decode};
use crate::projects::{Label, Namespace, Project};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REACHABILITY]

impl Docker {
    pub async fn reachable(&self, project: &Project, endpoints: &BTreeSet<SocketAddr>, bound: NonZero<usize>, window: Duration) -> Result<BTreeMap<SocketAddr, Result<(), DockerError>>, DockerError> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let started = HelperContainer::in_network(self, &project.namespace, project.network().name).await?;
        started.scoped(async |helper| Ok(self.reachable_from(helper.id(), endpoints, bound, window).await)).await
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

pub(super) fn dial(address: IpAddr, port: u16, limit: Duration) -> Vec<String> { ["nc", "-z", "-w", &seconds(limit), &address.to_string(), &port.to_string()].map(str::to_owned).into() }

pub(super) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

// --- [TUNNELS]

struct Tunnel {
    port: NonZero<u16>,
    #[cfg(feature = "ssh")]
    forward: Option<zirbana_ssh::forwarding::Forward>,
}

impl Tunnel {
    async fn close(self) -> Result<(), DockerError> {
        #[cfg(feature = "ssh")]
        if let Some(forward) = self.forward {
            forward.close().await?;
        }
        Ok(())
    }
}

impl Docker {
    pub async fn with_loopback<T, E: From<DockerError>>(&self, port: NonZero<u16>, run: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, E> {
        let tunnel = self.open_tunnel(port).await?;
        let result = run(tunnel.port).await;
        match tunnel.close().await {
            Err(error) if result.is_ok() => Err(error.into()),
            closed => {
                closed.unwrap_or_else(|error| tracing::warn!(%error, "could not close the forwarded port"));
                result
            }
        }
    }

    #[cfg_attr(not(feature = "ssh"), expect(clippy::unused_async, reason = "The `ssh` feature opens a forwarded port here"))]
    async fn open_tunnel(&self, port: NonZero<u16>) -> Result<Tunnel, DockerError> {
        Ok(match self.host() {
            #[cfg(feature = "ssh")]
            Host::Ssh(connection) => {
                let forward = connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into()).await?;
                Tunnel { port: forward.port(), forward: Some(forward) }
            }
            Host::Socket(_) | Host::VirtualMachine(_) => Tunnel {
                port,
                #[cfg(feature = "ssh")]
                forward: None,
            },
        })
    }
}

// --- [ESTABLISHED]

impl Docker {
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

    pub(crate) async fn drain_and_stop(&self, project: &Project, container: &str) -> Result<(), DockerError> {
        let held = self.container(container).await?.filter(is_running);
        let within = held.as_ref().and_then(|held| project.namespace.value(labels(held), Label::Drain)?.parse().ok()).map_or(Duration::ZERO, Duration::from_millis);
        if !within.is_zero()
            && let Err(error) = self.wait_idle(&project.namespace, container, within).await
        {
            tracing::warn!(container, %error, "could not watch the connections of a leaving container");
        }
        self.stop(container).await
    }

    async fn wait_idle(&self, namespace: &Namespace, container: &str, within: Duration) -> Result<(), DockerError> {
        let started = HelperContainer::in_network(self, namespace, format!("container:{container}")).await?;
        let idle = async |helper: &HelperContainer| {
            let mut pauses = pin!(pauses(Duration::from_millis(200), stream::pending::<()>()));
            loop {
                let sockets = self.tcp_sockets(helper.id()).await?;
                let listening = sockets.iter().filter(|socket| socket.state == TcpState::Listen).map(|socket| socket.local_address.port()).collect::<BTreeSet<_>>();
                if !sockets.iter().any(|socket| socket.state == TcpState::Established && listening.contains(&socket.local_address.port())) {
                    break Ok(());
                }
                pauses.next().await;
            }
        };
        started.scoped(async |helper| timeout(within, idle(helper)).await.unwrap_or(Ok(()))).await
    }
}

// --- [ACCEPTED]

impl Docker {
    pub(crate) async fn accepted_connections(&self, namespace: &Namespace, id: &str) -> Result<Option<u64>, DockerError> {
        const COUNT: &str = r#"for link in /sys/class/net/*; do link=${link##*/}; [ "$link" = lo ] || devices="${devices:+$devices, }\"$link\""; done
{
    echo 'add table netdev activity'
    echo 'add counter netdev activity accepted'
    [ -z "$devices" ] || printf '%s\n' "add chain netdev activity egress { type filter hook egress devices = { $devices } priority 0; policy accept; }" \
        'flush chain netdev activity egress' "$RULES"
    echo 'list counter netdev activity accepted'
} | nft --json --file -"#;
        let target = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        if !is_running(&target) {
            return Ok(None);
        }
        let mode = target.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
        (mode != "host" && !mode.starts_with("container:")).ok_or_else(|| DockerError::SharedNetwork { container: id.to_owned() })?;
        let platform = self.platform().await?;
        let image = self.acquire(&IMAGES.kube_proxy, Some(&platform)).await?;
        let networks = target.network_settings.and_then(|settings| settings.networks).unwrap_or_default();
        let limits = Limits { within: Duration::from_secs(30), bytes: 64 * 1024 };
        let body = ContainerCreateBody {
            image: Some(image.id.to_string()),
            env: Some(vec![format!("RULES={}", rules(id, &networks)?)]),
            host_config: Some(HostConfig { network_mode: Some(format!("container:{id}")), cap_add: Some(vec!["NET_ADMIN".to_owned()]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let started = HelperContainer::start(self, namespace, body, Some(&platform)).await?;
        let counted = started.scoped(async |helper| {
            let listing = helper.run(["sh", "-c", COUNT].map(str::to_owned).into(), limits).await?.success(helper.id(), "nft --json --file -".to_owned())?;
            let subject = format!("connection counter of container {id}");
            decode::<Value>(&subject, &listing)?.pointer("/nftables/1/counter/packets").and_then(Value::as_u64).ok_or_else(|| DockerError::missing(subject))
        });
        counted.await.map(Some)
    }
}

fn rules(container: &str, networks: &HashMap<String, EndpointSettings>) -> Result<String, DockerError> {
    let destinations = networks.values().flat_map(|endpoint| {
        [
            ("ip daddr", &endpoint.gateway, Some(32)),
            ("ip daddr !=", &endpoint.ip_address, endpoint.ip_prefix_len),
            ("ip6 daddr", &endpoint.ipv6_gateway, Some(128)),
            ("ip6 daddr !=", &endpoint.global_ipv6_address, endpoint.global_ipv6_prefix_len),
        ]
    });
    let parsed = destinations.filter_map(|(destination, address, length)| {
        let network = format!("{}/{}", address.as_deref().filter(|address| !address.is_empty())?, length?).parse::<IpNet>();
        Some(network.map(|network| (destination, network.trunc())).map_err(|source| DockerError::malformed(format!("address of container {container}"), source)))
    });
    let grouped = parsed.collect::<Result<BTreeSet<_>, _>>()?.into_iter().into_group_map().into_iter().sorted();
    let rules = grouped.map(|(destination, set)| format!("add rule netdev activity egress {destination} {{ {} }} tcp flags & (syn | ack) == syn | ack counter name accepted", set.iter().join(", ")));
    Ok(rules.into_iter().join("\n"))
}
