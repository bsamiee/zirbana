use core::net::{Ipv4Addr, SocketAddr};
use core::{iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::Retryable;
use bollard::models::{ContainerCreateBody, HostConfig};
use futures::{FutureExt, StreamExt, future};
use ipnet::IpNet;
use itertools::Itertools;
use procfs_core::net::{TcpNetEntries, TcpNetEntry, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};
use serde_json::Value;
use tokio::time::{Instant, timeout_at};
use zirbana_terminal::process::Process;

use super::{Container, commands::Commands, temporary};
use crate::client::{Docker, ProjectClient, RESPONSE_LIMIT, pauses, repeats};
use crate::errors::{DockerError, decode};
use crate::ownership::Label;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Connection {
    pub port: NonZero<u16>,
    pub peer: SocketAddr,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn dial(commands: Commands<'_>, server: SocketAddr, limit: Duration) -> Result<(), DockerError> {
    let seconds = limit.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string();
    commands.within(limit.saturating_add(RESPONSE_LIMIT)).exec(["nc", "-vvz", "-w", &seconds, &server.ip().to_string(), &server.port().to_string()]).await.map(drop)
}

fn incoming(sockets: &[TcpNetEntry]) -> BTreeSet<Connection> {
    let listening = sockets.iter().filter(|socket| socket.state == TcpState::Listen).map(|socket| socket.local_address.port()).collect::<BTreeSet<_>>();
    let is_live = |state: &TcpState| matches!(state, TcpState::Established | TcpState::FinWait1 | TcpState::CloseWait | TcpState::LastAck | TcpState::Closing);
    let live = sockets.iter().filter(|socket| is_live(&socket.state) && listening.contains(&socket.local_address.port()));
    let outside = live.filter_map(|socket| {
        let (local, peer) = (canonical(socket.local_address), canonical(socket.remote_address));
        let is_own = peer.ip() == local.ip() || peer.ip().is_loopback();
        (!is_own).then_some(Connection { port: NonZero::new(local.port())?, peer })
    });
    outside.collect()
}

const fn canonical(address: SocketAddr) -> SocketAddr { SocketAddr::new(address.ip().to_canonical(), address.port()) }

// --- [REACHABILITY]

impl ProjectClient {
    pub async fn unreachable(&self, endpoints: &BTreeSet<SocketAddr>, window: Duration) -> Result<BTreeMap<SocketAddr, DockerError>, DockerError> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let helper = temporary::Container::in_network(self, self.project.network().name).await?;
        let dialing = async |helper: &temporary::Container| {
            let dials = endpoints.iter().map(async |&endpoint| match dial(helper.commands(), endpoint, window).await {
                Err(refused @ DockerError::Exited { .. }) => Ok(Some((endpoint, refused))),
                answered => answered.map(|()| None),
            });
            future::join_all(dials).await.into_iter().filter_map(Result::transpose).collect()
        };
        helper.scoped(dialing).await
    }
}

// --- [TUNNELS]

impl Docker {
    pub async fn with_loopback<T, E: From<DockerError>>(&self, port: NonZero<u16>, run: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, E> {
        let forward = self.host().machine.forward(SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()))).await.map_err(DockerError::from)?;
        run(NonZero::new(forward.address.port()).unwrap_or(port)).await
    }
}

impl ProjectClient {
    pub async fn with_stream<T, E: From<DockerError>>(&self, container: &str, port: NonZero<u16>, work: impl AsyncFnOnce(Process<DockerError>) -> Result<T, E>) -> Result<T, E> {
        let helper = temporary::Container::beside(self, container).await?;
        helper.scoped(async |helper| work(helper.commands().open(["nc", &Ipv4Addr::LOCALHOST.to_string(), &port.to_string()]).await?).await).await
    }
}

// --- [ESTABLISHED]

impl ProjectClient {
    pub async fn drain(&self, container: &str, within: Duration) -> Result<BTreeSet<Connection>, DockerError> { self.drained(container, within, incoming).await }

    pub async fn drain_network(&self, container: &Container, network: &str, within: Duration) -> Result<BTreeSet<SocketAddr>, DockerError> {
        let ranges = container.subnets().filter(|range| container.addresses(network).any(|address| range.contains(&address))).collect_vec();
        let peers = |sockets: &[TcpNetEntry]| {
            let live = sockets.iter().filter(|socket| matches!(socket.state, TcpState::Established | TcpState::SynSent)).map(|socket| canonical(socket.remote_address));
            live.filter(|peer| ranges.iter().any(|range| range.contains(&peer.ip()))).collect::<BTreeSet<_>>()
        };
        self.drained(&container.id, within, peers).await
    }

    async fn drained<T: Ord + Send>(&self, container: &str, within: Duration, open: impl Fn(&[TcpNetEntry]) -> BTreeSet<T> + Sync) -> Result<BTreeSet<T>, DockerError> {
        const LONGEST_PAUSE: Duration = Duration::from_secs(5);
        let deadline = Instant::now() + within;
        let idle = || self.unless_stopped(container, self.until_idle(container, deadline, (within / 16).min(LONGEST_PAUSE), &open).boxed());
        let lost = |failure: &DockerError| failure.is_disconnected() && Instant::now() < deadline;
        Ok(idle.retry(repeats(LONGEST_PAUSE)).when(lost).await?.unwrap_or_default())
    }

    pub async fn drain_as_recorded(&self, leaving: &Container, limit: Duration) {
        let container = leaving.id.as_str();
        let recorded = leaving.recorded(&self.project.namespace, Label::Drain).ok().flatten().map(Duration::from_millis);
        let Some(within) = recorded.map(|within| within.min(limit)).filter(|within| !within.is_zero()) else { return };
        match self.drain(container, within).await {
            Ok(left) if left.is_empty() => (),
            Ok(left) => tracing::info!(container, peers = %left.iter().map(|connection| connection.peer).format(", "), "a leaving container stops with open connections, as its drain time is over"),
            Err(error) => tracing::warn!(container, error = %Report::new(&error), "could not watch the connections of a leaving container"),
        }
    }

    pub async fn drain_and_stop(&self, container: &str, limit: Duration) -> Result<(), DockerError> {
        if let Some(current) = self.container(container).await?.filter(Container::is_running) {
            let withdrawing = async {
                self.withdraw_aliases(&current.id).await.unwrap_or_else(|error| tracing::warn!(container, error = %Report::new(&error), "a leaving container could not give up its aliases"));
            };
            let (withdrawing, draining) = (withdrawing.boxed(), self.drain_as_recorded(&current, limit).boxed());
            let [first, last] = if current.served().next().is_none() { [withdrawing, draining] } else { [draining, withdrawing] };
            first.await;
            last.await;
        }
        self.stop(container).await
    }

    async fn sockets(&self, container: &str) -> Result<Vec<TcpNetEntry>, DockerError> {
        const COMMAND: [&str; 3] = ["cat", "/proc/net/tcp", "/proc/net/tcp6"];
        const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 0, page_size: 0, is_little_endian: cfg!(target_endian = "little") };
        let printed = self.commands(container).run(COMMAND).await?;
        let tables = if printed.stdout.is_empty() { printed.success(COMMAND.join(" ")).map_err(DockerError::exited(container))? } else { printed.stdout };
        let tables = String::from_utf8_lossy(&tables);
        let headed = iter::once("").chain(tables.lines().filter(|row| !row.contains("local_address"))).join("\n");
        let read = TcpNetEntries::from_buf_read(headed.as_bytes(), &SYSTEM).map_err(|source| DockerError::malformed(format!("TCP sockets of container {container}"), source));
        read.map(|TcpNetEntries(sockets)| sockets)
    }

    async fn until_idle<T: Ord + Send>(&self, container: &str, deadline: Instant, longest_pause: Duration, open: &(impl Fn(&[TcpNetEntry]) -> BTreeSet<T> + Sync)) -> Result<BTreeSet<T>, DockerError> {
        let watching = async |helper: &temporary::Container| {
            let mut pauses = pin!(pauses(longest_pause));
            loop {
                let left = open(&self.sockets(helper.id()).await?);
                if left.is_empty() || timeout_at(deadline, pauses.next()).await.is_err() {
                    break Ok(left);
                }
            }
        };
        temporary::Container::beside(self, container).await?.scoped(watching).await
    }
}

impl Docker {
    async fn unless_stopped<T>(&self, container: &str, work: impl Future<Output = Result<T, DockerError>>) -> Result<Option<T>, DockerError> {
        match work.await {
            Ok(done) => Ok(Some(done)),
            Err(failure) => match self.container(container).await {
                Ok(current) if !current.as_ref().is_some_and(Container::is_running) => Ok(None),
                Ok(_) | Err(_) => Err(failure),
            },
        }
    }
}

// --- [ACCEPTED]

impl ProjectClient {
    pub(crate) async fn accepted_connections(&self, id: &str) -> Result<Option<u64>, DockerError> {
        let Some(container) = self.container(id).await?.filter(Container::is_running) else { return Ok(None) };
        let mode = container.inspection.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
        (mode != "host" && !mode.starts_with("container:")).ok_or_else(|| DockerError::missing(format!("network of its own for container {id}")))?;
        self.unless_stopped(id, Box::pin(self.count_accepted(&container))).await
    }

    async fn count_accepted(&self, container: &Container) -> Result<u64, DockerError> {
        const COUNT: &str = r#"for link in /sys/class/net/*; do link=${link##*/}; [ "$link" = lo ] || devices="${devices:+$devices, }\"$link\""; done
{
    echo 'add table netdev activity'
    echo 'add counter netdev activity accepted'
    [ -z "$devices" ] || printf '%s\n' "add chain netdev activity egress { type filter hook egress devices = { $devices } priority 0; policy accept; }" \
        'flush chain netdev activity egress' "$RULES"
    echo 'list counter netdev activity accepted'
} | nft --json --file -"#;
        let id = &container.id;
        let image = self.acquire(&temporary::IMAGES.kube_proxy, None).await?;
        let host = HostConfig { network_mode: Some(format!("container:{id}")), cap_add: Some(vec!["NET_ADMIN".to_owned()]), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image.id.to_string()), env: Some(vec![format!("RULES={}", rules(container))]), host_config: Some(host), ..ContainerCreateBody::default() };
        let helper = temporary::Container::start(self, body, None).await?;
        let listing = helper.scoped(async |helper| helper.commands().run(["sh", "-c", COUNT]).await?.success("nft --json --file -").map_err(DockerError::exited(id))).await?;
        let subject = format!("connection counter of container {id}");
        let table = decode::<Value>(&subject, &listing)?;
        let counted = table.get("nftables").and_then(Value::as_array).and_then(|entries| entries.iter().find_map(|entry| entry.pointer("/counter/packets")?.as_u64()));
        counted.ok_or_else(|| DockerError::missing(subject))
    }
}

fn rules(container: &Container) -> String {
    let outside = container.gateways().map(|gateway| ("daddr", IpNet::from(gateway))).chain(container.subnets().map(|subnet| ("daddr !=", subnet)));
    let family = |network: IpNet| match network {
        IpNet::V4(_) => "ip",
        IpNet::V6(_) => "ip6",
    };
    let destinations = outside.map(|(destination, network)| ((family(network), destination), network)).collect::<BTreeSet<_>>();
    let rules = destinations.into_iter().into_group_map().into_iter().sorted().map(|((family, destination), networks)| {
        let set = networks.iter().join(", ");
        format!("add rule netdev activity egress {family} {destination} {{ {set} }} tcp flags & (syn | ack) == syn | ack counter name accepted")
    });
    rules.into_iter().join("\n")
}
