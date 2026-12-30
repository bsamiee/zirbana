use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::{num::NonZero, pin::Pin, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{ExponentialBuilder, Retryable};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use futures::{FutureExt, StreamExt, TryStreamExt, stream::FuturesUnordered};
use ipnet::IpNet;
use itertools::Itertools;
use procfs_core::net::{TcpNetEntries, TcpNetEntry, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, Join};
use tokio::time::{Instant, timeout_at};
use zirbana_terminal::process::line;

use super::{Container, exec::Limits, temporary};
use crate::client::{Docker, pauses};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Namespace, Project};
#[cfg(feature = "ssh")]
use crate::{client::Host, errors::ConnectionError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Connection {
    pub port: NonZero<u16>,
    pub peer: SocketAddr,
}

struct Sockets(Vec<TcpNetEntry>);

impl Sockets {
    fn read(container: &str, tables: &[u8]) -> Result<Self, DockerError> {
        const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 0, page_size: 0, is_little_endian: cfg!(target_endian = "little") };
        let tables = String::from_utf8_lossy(tables);
        let headed = iter::once("").chain(tables.lines().filter(|row| !row.contains("local_address"))).join("\n");
        let read = TcpNetEntries::from_buf_read(headed.as_bytes(), &SYSTEM);
        read.map(|TcpNetEntries(sockets)| Self(sockets)).map_err(|source| DockerError::malformed(format!("TCP sockets of container {container}"), source))
    }

    fn incoming(&self) -> BTreeSet<Connection> {
        let listening = self.0.iter().filter(|socket| socket.state == TcpState::Listen).map(|socket| socket.local_address.port()).collect::<BTreeSet<_>>();
        let is_live = |state: &TcpState| matches!(state, TcpState::Established | TcpState::FinWait1 | TcpState::CloseWait | TcpState::LastAck | TcpState::Closing);
        let live = self.0.iter().filter(|socket| is_live(&socket.state) && listening.contains(&socket.local_address.port()));
        let outside = live.filter_map(|socket| {
            let (local, peer) = (canonical(socket.local_address), canonical(socket.remote_address));
            let is_own = peer.ip() == local.ip() || peer.ip().is_loopback();
            (!is_own).then_some(Connection { port: NonZero::new(local.port())?, peer })
        });
        outside.collect()
    }

    fn peers(&self) -> BTreeSet<SocketAddr> {
        self.0.iter().filter(|socket| matches!(socket.state, TcpState::Established | TcpState::SynSent)).map(|socket| canonical(socket.remote_address)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn canonical(address: SocketAddr) -> SocketAddr { SocketAddr::new(address.ip().to_canonical(), address.port()) }

pub(super) fn dial(server: SocketAddr, limit: Duration) -> Vec<String> { ["nc", "-vvz", "-w", &seconds(limit), &server.ip().to_string(), &server.port().to_string()].map(str::to_owned).into() }

pub(super) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

// --- [REACHABILITY]

impl Docker {
    pub async fn unreachable(&self, project: &Project, endpoints: &BTreeSet<SocketAddr>, window: Duration) -> Result<BTreeMap<SocketAddr, DockerError>, DockerError> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let helper = temporary::Container::in_network(self, &project.namespace, project.network().name).await?;
        let limits = Limits { within: window.saturating_add(Limits { .. }.within), .. };
        let dialing = async |helper: &temporary::Container| {
            let dials = endpoints.iter().map(async |&endpoint| {
                let command = dial(endpoint, window);
                let answer = helper.run(command.clone(), limits).await?.success(|| line(&command));
                Ok::<_, DockerError>(answer.err().map(|refused| (endpoint, DockerError::exited(helper.id())(refused))))
            });
            dials.collect::<FuturesUnordered<_>>().try_filter_map(async |unreached| Ok(unreached)).try_collect().await
        };
        helper.scoped(dialing).await
    }
}

// --- [TUNNELS]

impl Docker {
    pub async fn with_loopback<T, E: From<DockerError>>(&self, port: NonZero<u16>, run: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, E> {
        #[cfg(feature = "ssh")]
        if let Host::Ssh(connection) = self.host() {
            let loopback = |number| SocketAddr::from((Ipv4Addr::LOCALHOST, number));
            let connection = connection.current().await.map_err(|source| DockerError::from(ConnectionError::Ssh(source)))?;
            let forward = connection.forward_local(loopback(0), loopback(port.get()).into()).await.map_err(|source| DockerError::from(ConnectionError::from(source)))?;
            let local = NonZero::new(forward.address().port()).ok_or_else(|| DockerError::missing(format!("local port of the tunnel to port {port}")))?;
            let result = run(local).await;
            if let Err(error) = forward.close().await {
                tracing::warn!(port = %local, error = %Report::new(&error), "a forwarded port ended in failure");
            }
            return result;
        }
        run(port).await
    }

    pub async fn with_stream<T, E: From<DockerError>>(
        &self,
        namespace: &Namespace,
        container: &str,
        port: NonZero<u16>,
        work: impl AsyncFnOnce(Join<Pin<Box<dyn AsyncRead + Send>>, Pin<Box<dyn AsyncWrite + Send>>>) -> Result<T, E>,
    ) -> Result<T, E> {
        let helper = temporary::Container::in_network(self, namespace, format!("container:{container}")).await?;
        let connecting = async |helper: &temporary::Container| {
            let command = ["nc".to_owned(), Ipv4Addr::LOCALHOST.to_string(), port.to_string()].into();
            let attached = self.attach_exec(helper.id(), ExecConfig { attach_stdin: Some(true), cmd: Some(command), ..ExecConfig::default() }).await?;
            Ok(work(attached.into_stream()).await)
        };
        helper.scoped(connecting).await?
    }
}

// --- [ESTABLISHED]

impl Docker {
    pub async fn tcp_peers(&self, container: &str) -> Result<BTreeSet<SocketAddr>, DockerError> { self.sockets(container).await.map(|sockets| sockets.peers()) }

    async fn sockets(&self, container: &str) -> Result<Sockets, DockerError> {
        const COMMAND: [&str; 3] = ["cat", "/proc/net/tcp", "/proc/net/tcp6"];
        let printed = self.capture(container, ExecConfig { cmd: Some(COMMAND.map(str::to_owned).into()), ..ExecConfig::default() }, None, Limits { .. }).await?;
        let tables = if printed.stdout.is_empty() { printed.success(|| COMMAND.join(" ")).map_err(DockerError::exited(container))? } else { printed.stdout };
        Sockets::read(container, &tables)
    }

    pub async fn connections(&self, namespace: &Namespace, container: &str) -> Result<BTreeSet<Connection>, DockerError> { self.drain(namespace, container, Duration::ZERO).await }

    pub async fn drain(&self, namespace: &Namespace, container: &str, within: Duration) -> Result<BTreeSet<Connection>, DockerError> {
        const LONGEST_PAUSE: Duration = Duration::from_secs(5);
        let deadline = Instant::now() + within;
        let idle = || self.unless_stopped(container, self.until_idle(namespace, container, deadline, (within / 16).min(LONGEST_PAUSE)).boxed());
        let lost = |failure: &DockerError| failure.is_disconnected() && Instant::now() < deadline;
        let retries = ExponentialBuilder::default().with_jitter().with_max_delay(LONGEST_PAUSE).without_max_times();
        Ok(idle.retry(retries).when(lost).await?.unwrap_or_default())
    }

    async fn until_idle(&self, namespace: &Namespace, container: &str, deadline: Instant, longest_pause: Duration) -> Result<BTreeSet<Connection>, DockerError> {
        let watching = async |helper: &temporary::Container| {
            let mut pauses = pin!(pauses(longest_pause));
            loop {
                let left = self.sockets(helper.id()).await?.incoming();
                if left.is_empty() || timeout_at(deadline, pauses.next()).await.is_err() {
                    break Ok(left);
                }
            }
        };
        temporary::Container::in_network(self, namespace, format!("container:{container}")).await?.scoped(watching).await
    }

    async fn unless_stopped<T>(&self, container: &str, work: impl Future<Output = Result<T, DockerError>>) -> Result<Option<T>, DockerError> {
        match work.await {
            Ok(done) => Ok(Some(done)),
            Err(failure) => match self.container(container).await {
                Ok(current) if !current.as_ref().is_some_and(Container::is_running) => Ok(None),
                Ok(_) | Err(_) => Err(failure),
            },
        }
    }

    pub async fn drain_as_recorded(&self, project: &Project, leaving: &Container) { self.drain_up_to(project, leaving, Duration::MAX).await }

    async fn drain_up_to(&self, project: &Project, leaving: &Container, limit: Duration) {
        let container = leaving.id.as_str();
        let recorded = project.namespace.value(leaving.labels(), Label::Drain).and_then(|milliseconds| milliseconds.parse().ok()).map(Duration::from_millis);
        let Some(within) = recorded.map(|within| within.min(limit)).filter(|within| !within.is_zero()) else { return };
        match self.drain(&project.namespace, container, within).await {
            Ok(left) if left.is_empty() => (),
            Ok(left) => tracing::info!(container, peers = %left.iter().map(|connection| connection.peer).format(", "), "a leaving container stops with open connections, as its drain time is over"),
            Err(error) => tracing::warn!(container, error = %Report::new(&error), "could not watch the connections of a leaving container"),
        }
    }

    pub async fn drain_and_stop(&self, project: &Project, container: &str, limit: Duration) -> Result<(), DockerError> {
        if let Some(current) = self.container(container).await?.filter(Container::is_running) {
            let withdrawing = async || {
                self.withdraw_aliases(&project.namespace, &current.id)
                    .await
                    .unwrap_or_else(|error| tracing::warn!(container, error = %Report::new(&error), "a leaving container could not give up its aliases"));
            };
            match current.served().next() {
                None => {
                    withdrawing().await;
                    self.drain_up_to(project, &current, limit).await;
                }
                Some(_) => {
                    self.drain_up_to(project, &current, limit).await;
                    withdrawing().await;
                }
            }
        }
        self.stop(container).await
    }
}

// --- [ACCEPTED]

impl Docker {
    pub(crate) async fn accepted_connections(&self, namespace: &Namespace, id: &str) -> Result<Option<u64>, DockerError> {
        let Some(container) = self.container(id).await?.filter(Container::is_running) else { return Ok(None) };
        let mode = container.inspection.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
        (mode != "host" && !mode.starts_with("container:")).ok_or_else(|| DockerError::SharedNetwork { container: id.to_owned() })?;
        self.unless_stopped(id, Box::pin(self.count_accepted(namespace, &container))).await
    }

    async fn count_accepted(&self, namespace: &Namespace, container: &Container) -> Result<u64, DockerError> {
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
        let helper = temporary::Container::start(self, namespace, body, None).await?;
        let command = ["sh", "-c", COUNT].map(str::to_owned).into();
        let listing = helper.scoped(async |helper| helper.run(command, Limits { .. }).await?.success(|| "nft --json --file -".to_owned()).map_err(DockerError::exited(id))).await?;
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
