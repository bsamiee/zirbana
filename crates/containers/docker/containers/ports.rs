#[cfg(feature = "ssh")]
use core::net::Ipv4Addr;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;

use bollard::models::{ContainerInspectResponse, ExecConfig, HostConfig, PortMap, PortSummaryTypeEnum};
use itertools::Itertools;
use procfs_core::net::{TcpNetEntries, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};

use crate::client::Docker;
#[cfg(feature = "ssh")]
use crate::client::Host;
use crate::containers::is_running;
use crate::errors::DockerError;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BINDINGS]

pub fn bindings(ports: Option<&PortMap>) -> impl Iterator<Item = (&str, Option<IpAddr>, Option<NonZero<u16>>)> {
    binding_rows(ports).map(|(target, address, port)| (target, address.filter(|address| !address.is_unspecified()), port))
}

fn binding_rows(ports: Option<&PortMap>) -> impl Iterator<Item = (&str, Option<IpAddr>, Option<NonZero<u16>>)> {
    ports.into_iter().flatten().flat_map(|(target, bindings)| {
        bindings.iter().flatten().map(move |binding| {
            let address = binding.host_ip.as_deref().and_then(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_canonical());
            (target.as_str(), address, binding.host_port.as_deref().and_then(|port| port.parse().ok()))
        })
    })
}

fn fixed_ports(ports: Option<&PortMap>) -> impl Iterator<Item = (PortSummaryTypeEnum, NonZero<u16>, Option<IpAddr>)> {
    bindings(ports).filter_map(|(target, address, fixed)| {
        let protocol = target.rsplit_once('/').map_or(Ok(PortSummaryTypeEnum::TCP), |(_, protocol)| protocol.parse()).ok()?;
        Some((protocol, fixed?, address))
    })
}

pub(crate) fn conflict(left: Option<&PortMap>, right: Option<&PortMap>) -> bool {
    fixed_ports(left).any(|(left_protocol, left_port, left_host)| {
        fixed_ports(right)
            .any(|(right_protocol, right_port, right_host)| left_protocol == right_protocol && left_port == right_port && left_host.zip(right_host).is_none_or(|(one, other)| one == other))
    })
}

pub(crate) fn matches(requested: &HostConfig, held: &ContainerInspectResponse) -> bool {
    let declared = binding_rows(requested.port_bindings.as_ref()).sorted_unstable().collect::<Vec<_>>();
    let Some(current) = &held.host_config else { return declared.is_empty() && requested.publish_all_ports != Some(true) };
    let publish_all = requested.publish_all_ports == Some(true);
    if publish_all != (current.publish_all_ports == Some(true)) || declared.iter().copied().ne(binding_rows(current.port_bindings.as_ref()).sorted_unstable()) {
        return false;
    }
    let served = binding_rows(held.network_settings.as_ref().and_then(|network| network.ports.as_ref())).collect::<Vec<_>>();
    let covers = |&(target, address, port): &(&str, Option<IpAddr>, Option<NonZero<u16>>), &(live_target, live_address, live_port): &(&str, Option<IpAddr>, Option<NonZero<u16>>)| {
        target == live_target && address.is_none_or(|address| live_address == Some(address)) && live_port.is_some_and(|live_port| port.is_none_or(|port| live_port == port))
    };
    !is_running(held)
        || declared.iter().all(|binding| served.iter().any(|live| covers(binding, live))) && (publish_all || served.iter().all(|live| declared.iter().any(|binding| covers(binding, live))))
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> {
    observed
        .iter()
        .flat_map(|held| {
            let declared = held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
            let live = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
            fixed_ports(declared).chain(fixed_ports(live))
        })
        .map(|(_, port, _)| port)
        .collect()
}

pub(crate) fn allocated(message: &str) -> Option<NonZero<u16>> {
    let allocated = message.strip_suffix(" failed: port is already allocated").and_then(|bound| bound.rsplit_once("Bind for ")?.1.rsplit_once(':')?.1.parse().ok());
    allocated.or_else(|| {
        message.contains("address already in use").then_some(())?;
        let (_, binding) = message.split_once("failed to bind host port for ")?;
        let digits = match binding.split_once("]:") {
            Some((_, port)) if binding.starts_with('[') => port,
            _ => binding.split_once(':')?.1,
        };
        digits.split(|character: char| !character.is_ascii_digit()).next()?.parse().ok()
    })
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
        const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 0, page_size: 0, is_little_endian: cfg!(target_endian = "little") };
        let command = ["cat", "/proc/net/tcp", "/proc/net/tcp6"].map(str::to_owned).into();
        let output = self.output(container, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
        let subject = || format!("TCP socket table of container {container}");
        let output = str::from_utf8(&output).map_err(|source| DockerError::malformed(subject(), source))?;
        let headers = output
            .split_inclusive('\n')
            .scan(0, |offset, line| {
                let start = *offset;
                *offset += line.len();
                Some((start, line))
            })
            .filter_map(|(start, line)| {
                let mut words = line.split_ascii_whitespace();
                matches!([words.next(), words.next(), words.next(), words.next()], [Some("sl"), Some("local_address"), Some("rem_address" | "remote_address"), Some("st")]).then_some(start)
            })
            .collect::<Vec<_>>();
        let [0, split] = headers.as_slice() else { return Err(DockerError::malformed(subject(), io::Error::new(io::ErrorKind::InvalidData, "expected IPv4 and IPv6 TCP tables"))) };
        let tables = <[&str; 2]>::from(output.split_at(*split));
        let sockets =
            tables.into_iter().map(|table| TcpNetEntries::from_buf_read(table.as_bytes(), &SYSTEM)).collect::<Result<Vec<_>, _>>().map_err(|source| DockerError::malformed(subject(), source))?;
        let established = sockets.into_iter().flat_map(|TcpNetEntries(entries)| entries).filter(|socket| socket.state == TcpState::Established);
        Ok(established.map(|socket| SocketAddr::new(socket.remote_address.ip().to_canonical(), socket.remote_address.port())).collect())
    }
}
