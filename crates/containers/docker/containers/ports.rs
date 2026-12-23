use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::models::{ContainerInspectResponse, ExecConfig, PortMap, PortSummaryTypeEnum};
use itertools::Itertools;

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
            .any(|(right_protocol, right_port, right_host)| left_protocol == right_protocol && left_port == right_port && left_host.zip(right_host).is_none_or(|(ports, conflicts)| ports == conflicts))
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
    pub async fn tcp_peers(&self, container: &str, port: Option<NonZero<u16>>) -> Result<BTreeSet<SocketAddr>, DockerError> {
        let argv = ["cat", "/proc/net/tcp", "/proc/net/tcp6"].map(str::to_owned).into();
        let output = self.output(container, ExecConfig { cmd: Some(argv), ..ExecConfig::default() }).await?;
        let invalid = || DockerError::SocketTable { container: container.to_owned() };
        let table = core::str::from_utf8(&output).map_err(|_| invalid())?;
        table
            .lines()
            .filter(|line| !line.trim_start().starts_with("sl"))
            .filter_map(|line| {
                let fields = line.split_ascii_whitespace().next_chunk::<4>();
                match fields {
                    Ok([_, local, remote, "01"]) => Some((|| {
                        let (_, local) = local.split_once(':').ok_or_else(invalid)?;
                        let local = u16::from_str_radix(local, 16).map_err(|_| invalid())?;
                        let remote = parse_socket(remote).ok_or_else(invalid)?;
                        Ok(port.is_none_or(|port| port.get() == local).then_some(remote))
                    })()),
                    Ok(_) => None,
                    Err(_) => Some(Err(invalid())),
                }
            })
            .flatten_ok()
            .collect()
    }
}

fn parse_socket(value: &str) -> Option<SocketAddr> {
    let (address, port) = value.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let word = |hex: &[u8]| {
        let word = u32::from_str_radix(str::from_utf8(hex).ok()?, 16).ok()?;
        Some(cfg_select! {
            target_endian = "little" => word.to_le_bytes(),
            _ => word.to_be_bytes(),
        })
    };
    let address = match address.as_bytes() {
        bytes @ [_, _, _, _, _, _, _, _] => IpAddr::V4(Ipv4Addr::from(word(bytes)?)),
        bytes if bytes.len() == 32 => {
            let ([first, second, third, fourth], []) = bytes.as_chunks::<8>() else { return None };
            let words = [word(first)?, word(second)?, word(third)?, word(fourth)?];
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(words.as_flattened()).ok()?)).to_canonical()
        }
        _ => return None,
    };
    Some(SocketAddr::new(address, port))
}
