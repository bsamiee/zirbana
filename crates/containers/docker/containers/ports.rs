use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::models::{ContainerInspectResponse, ExecConfig, PortMap, PortSummaryTypeEnum};
use procfs_core::net::{TcpNetEntries, TcpState};
use procfs_core::{ExplicitSystemInfo, FromBufReadSI};

use crate::client::Docker;
use crate::errors::DockerError;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BINDINGS]

pub fn bindings(ports: Option<&PortMap>) -> impl Iterator<Item = (&str, Option<IpAddr>, Option<NonZero<u16>>)> {
    ports.into_iter().flatten().flat_map(|(target, bindings)| {
        bindings.iter().flatten().map(move |binding| {
            let address = binding.host_ip.as_deref().and_then(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_canonical()).filter(|address| !address.is_unspecified());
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
    pub async fn tcp_peers(&self, container: &str) -> Result<BTreeSet<SocketAddr>, DockerError> {
        const HEADING: &str = "  sl  local_address";
        const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 0, page_size: 0, is_little_endian: cfg!(target_endian = "little") };
        let command = ["cat", "/proc/net/tcp", "/proc/net/tcp6"].map(str::to_owned).into();
        let output = self.output(container, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
        let subject = || format!("TCP socket table of container {container}");
        let tables = str::from_utf8(&output).map_err(|source| DockerError::malformed(subject(), source))?.split(HEADING).skip(1);
        let sockets = tables.map(|table| TcpNetEntries::from_buf_read(table.as_bytes(), &SYSTEM)).collect::<Result<Vec<_>, _>>().map_err(|source| DockerError::malformed(subject(), source))?;
        let established = sockets.into_iter().flat_map(|TcpNetEntries(entries)| entries).filter(|socket| socket.state == TcpState::Established);
        Ok(established.map(|socket| SocketAddr::new(socket.remote_address.ip().to_canonical(), socket.remote_address.port())).collect())
    }
}
