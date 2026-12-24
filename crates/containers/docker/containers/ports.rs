use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::models::{ContainerInspectResponse, HostConfig, PortMap, PortSummaryTypeEnum};
use itertools::Itertools;

use crate::containers::is_running;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn bindings(ports: Option<&PortMap>) -> impl Iterator<Item = (&str, Option<IpAddr>, Option<NonZero<u16>>)> {
    binding_rows(ports).map(|(target, address, port)| (target, address.filter(|address| !address.is_unspecified()), port))
}

pub(super) fn binding_rows(ports: Option<&PortMap>) -> impl Iterator<Item = (&str, Option<IpAddr>, Option<NonZero<u16>>)> {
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
    let taken = message.contains("address already in use") || message.ends_with("port is already allocated");
    let (_, binding) = message.split_once("failed to bind host port ").or_else(|| message.split_once("Bind for ")).filter(|_| taken)?;
    binding.split(['/', ' ']).next()?.rsplit_once(':')?.1.parse().ok()
}
