use core::future::ready;
#[cfg(feature = "ssh")]
use core::net::Ipv4Addr;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, ExecConfig, HostConfig};
use futures::FutureExt;
use futures::future::BoxFuture;
use ipnet::IpNet;
use itertools::Itertools;
use procfs_core::net::{TcpNetEntries, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};
use serde_json::Value;
use tokio::time::timeout;
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::client::{Docker, Host};
use crate::containers::exec::Limits;
use crate::containers::helpers::{HelperContainer, IMAGES};
use crate::containers::ports::served;
use crate::containers::{is_running, labels};
#[cfg(feature = "ssh")]
use crate::errors::ConnectionError;
use crate::errors::{DockerError, decode};
use crate::projects::{Label, Namespace, Project};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REACHABILITY]

impl Docker {
    pub async fn unreachable(&self, project: &Project, endpoints: &BTreeSet<SocketAddr>, window: Duration) -> Result<BTreeMap<SocketAddr, DockerError>, DockerError> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let started = HelperContainer::in_network(self, &project.namespace, project.network().name).await?;
        started.scoped(async |helper| self.unreachable_from(helper.id(), endpoints, window).await).await
    }

    pub async fn unreachable_from(&self, container: &str, endpoints: &BTreeSet<SocketAddr>, window: Duration) -> Result<BTreeMap<SocketAddr, DockerError>, DockerError> {
        const DIAL_ALL: &str = r#"for dial; do
    { said=$($dial 2>&1); printf '%s\t%s\t%s\n' "$?" "$dial" "${said%%$'\n'*}"; } &
done
wait"#;
        let dials = endpoints.iter().map(|&end| (end, dial(end.ip(), end.port(), window).join(" "))).collect::<BTreeMap<_, _>>();
        let command = ["sh", "-c", DIAL_ALL, "sh"].map(str::to_owned).into_iter().chain(dials.values().cloned()).collect();
        let limits = Limits { within: window.saturating_add(Limits { .. }.within), .. };
        let config = ExecConfig { cmd: Some(command), ..ExecConfig::default() };
        let printed = self.capture(container, config, None, limits).await?.success(|| "nc".to_owned()).map_err(DockerError::exited(container))?;
        let printed = String::from_utf8_lossy(&printed);
        let answers = printed.lines().filter_map(|line| {
            let [status, dialed, reason] = line.splitn(3, '\t').collect_array()?;
            Some((dialed, (status.parse::<u32>().ok()?, reason)))
        });
        let answers = answers.collect::<HashMap<_, _>>();
        let unreached = dials.into_iter().filter_map(|(end, dialed)| match answers.get(dialed.as_str()) {
            Some((0, _)) => None,
            Some(&(status, reason)) => Some((end, DockerError::exited(container)(CommandError { command: dialed, status: ExitStatus::Exited(status), diagnostic: reason.to_owned() }))),
            None => Some((end, DockerError::missing(dialed))),
        });
        Ok(unreached.collect())
    }
}

pub(super) fn dial(address: IpAddr, port: u16, limit: Duration) -> Vec<String> { ["nc", "-vvz", "-w", &seconds(limit), &address.to_string(), &port.to_string()].map(str::to_owned).into() }

pub(super) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

// --- [TUNNELS]

impl Docker {
    pub async fn with_loopback<T, E: From<DockerError>>(&self, port: NonZero<u16>, run: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, E> {
        let (port, closing) = self.open_tunnel(port).await?;
        let result = run(port).await;
        closing.await;
        result
    }

    #[cfg_attr(not(feature = "ssh"), expect(clippy::unused_async, reason = "The `ssh` feature opens a forwarded port here"))]
    async fn open_tunnel(&self, port: NonZero<u16>) -> Result<(NonZero<u16>, BoxFuture<'static, ()>), DockerError> {
        Ok(match self.host() {
            #[cfg(feature = "ssh")]
            Host::Ssh(connection) => {
                let loopback = |number| SocketAddr::from((Ipv4Addr::LOCALHOST, number));
                let forward = connection.forward_local(loopback(0), loopback(port.get()).into()).await.map_err(ConnectionError::from)?;
                let local = NonZero::new(forward.address().port()).ok_or_else(|| DockerError::missing(format!("local port of the tunnel to port {port}")))?;
                let closing = async move {
                    if let Err(error) = forward.close().await {
                        tracing::warn!(port = %local, error = %Report::new(&error), "a forwarded port ended in failure");
                    }
                };
                (local, closing.boxed())
            }
            Host::Socket(_) | Host::VirtualMachine(_) => (port, ready(()).boxed()),
        })
    }
}

// --- [ESTABLISHED]

impl Docker {
    pub async fn tcp_peers(&self, container: &str) -> Result<BTreeSet<SocketAddr>, DockerError> {
        const TABLE: &str = "echo; sed /local_address/d /proc/net/tcp*";
        const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 0, page_size: 0, is_little_endian: cfg!(target_endian = "little") };
        let command = ["sh", "-c", TABLE].map(str::to_owned).into();
        let table = self.output(container, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
        let malformed = |source| DockerError::malformed(format!("TCP socket table of container {container}"), source);
        let TcpNetEntries(sockets) = TcpNetEntries::from_buf_read(table.as_slice(), &SYSTEM).map_err(malformed)?;
        let connected = sockets.into_iter().filter(|socket| matches!(socket.state, TcpState::Established | TcpState::SynSent)).map(|socket| socket.remote_address);
        Ok(connected.map(|peer| SocketAddr::new(peer.ip().to_canonical(), peer.port())).collect())
    }

    pub(crate) async fn drain_and_stop(&self, project: &Project, container: &str) -> Result<(), DockerError> {
        if let Some(held) = self.container(container).await?.filter(is_running) {
            let withdrawing = async || {
                self.withdraw_aliases(&held).await.unwrap_or_else(|error| tracing::warn!(container, error = %Report::new(&error), "a leaving container could not give up its aliases"));
            };
            let draining = async || {
                let stated = project.namespace.value(labels(&held), Label::Drain).and_then(|stated| stated.parse().ok());
                let watched = self.wait_idle(&project.namespace, container, stated.map_or(Duration::ZERO, Duration::from_millis)).await;
                watched.unwrap_or_else(|error| tracing::warn!(container, error = %Report::new(&error), "could not watch the connections of a leaving container"));
            };
            match served(&held).next() {
                None => {
                    withdrawing().await;
                    draining().await;
                }
                Some(_) => {
                    draining().await;
                    withdrawing().await;
                }
            }
        }
        self.stop(container).await
    }

    async fn wait_idle(&self, namespace: &Namespace, container: &str, within: Duration) -> Result<(), DockerError> {
        const UNTIL_IDLE: &str = r#"until awk '
    { split($2, end, ":") }
    $4 == "0A" { listening[end[2]] }
    $4 ~ /^(01|04|08|09|0B)$/ { held[end[2]] }
    END { for (port in held) if (port in listening) exit 1 }
' /proc/net/tcp*; do sleep 0.2; done"#;
        if within.is_zero() {
            return Ok(());
        }
        let watching = async {
            let started = HelperContainer::in_network(self, namespace, format!("container:{container}")).await?;
            let command = ["sh", "-c", UNTIL_IDLE].map(str::to_owned).into();
            let watched = started.scoped(async |helper| helper.run(command, Limits { within, .. }).await?.success(|| "awk".to_owned()).map_err(DockerError::exited(container)));
            watched.await.map(drop)
        };
        timeout(within, watching).await.unwrap_or(Ok(()))
    }
}

// --- [ACCEPTED]

impl Docker {
    pub(crate) async fn accepted_connections(&self, namespace: &Namespace, id: &str) -> Result<Option<u64>, DockerError> {
        let Some(held) = self.container(id).await?.filter(is_running) else { return Ok(None) };
        let mode = held.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
        (mode != "host" && !mode.starts_with("container:")).ok_or_else(|| DockerError::SharedNetwork { container: id.to_owned() })?;
        match Box::pin(self.count_accepted(namespace, id, held)).await {
            Ok(accepted) => Ok(Some(accepted)),
            Err(failure) => match self.container(id).await {
                Ok(current) if !current.as_ref().is_some_and(is_running) => Ok(None),
                _ => Err(failure),
            },
        }
    }

    async fn count_accepted(&self, namespace: &Namespace, id: &str, held: ContainerInspectResponse) -> Result<u64, DockerError> {
        const COUNT: &str = r#"for link in /sys/class/net/*; do link=${link##*/}; [ "$link" = lo ] || devices="${devices:+$devices, }\"$link\""; done
{
    echo 'add table netdev activity'
    echo 'add counter netdev activity accepted'
    [ -z "$devices" ] || printf '%s\n' "add chain netdev activity egress { type filter hook egress devices = { $devices } priority 0; policy accept; }" \
        'flush chain netdev activity egress' "$RULES"
    echo 'list counter netdev activity accepted'
} | nft --json --file -"#;
        let networks = held.network_settings.and_then(|settings| settings.networks).unwrap_or_default();
        let rules = rules(id, &networks)?;
        let image = self.acquire(&IMAGES.kube_proxy, None).await?;
        let host = HostConfig { network_mode: Some(format!("container:{id}")), cap_add: Some(vec!["NET_ADMIN".to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image.id.to_string()), env: Some(vec![format!("RULES={rules}")]), host_config: Some(host), ..ContainerCreateBody::default() };
        let started = HelperContainer::start(self, namespace, body, None).await?;
        let command = ["sh", "-c", COUNT].map(str::to_owned).into();
        let listing = started.scoped(async |helper| helper.run(command, Limits { .. }).await?.success(|| "nft --json --file -".to_owned()).map_err(DockerError::exited(id))).await?;
        let subject = format!("connection counter of container {id}");
        let counted = decode::<Value>(&subject, &listing)?.pointer("/nftables/1/counter/packets").and_then(Value::as_u64);
        counted.ok_or_else(|| DockerError::missing(subject))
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
        let address = address.as_deref().filter(|address| !address.is_empty())?;
        let network = format!("{address}/{}", length?).parse::<IpNet>();
        let malformed = |source| DockerError::malformed(format!("address `{address}` of container {container}"), source);
        Some(network.map(|network| (destination, network.trunc())).map_err(malformed))
    });
    let grouped = parsed.collect::<Result<BTreeSet<_>, _>>()?.into_iter().into_group_map();
    let rules = grouped.into_iter().sorted().map(|(destination, addresses)| {
        let set = addresses.iter().join(", ");
        format!("add rule netdev activity egress {destination} {{ {set} }} tcp flags & (syn | ack) == syn | ack counter name accepted")
    });
    Ok(rules.into_iter().join("\n"))
}
