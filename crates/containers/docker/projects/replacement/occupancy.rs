use core::net::IpAddr;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, Mount, MountPoint, MountType};
use itertools::iproduct;

use crate::containers::{is_active, is_running, ports};
use crate::devices::{are_apart, mapped, requested};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Succession {
    #[default]
    Idle,
    Beside,
    InTurn,
}

impl Succession {
    pub(in crate::projects) fn new(alone: Option<&ContainerCreateBody>, predecessor: Option<&ContainerInspectResponse>) -> Self {
        match predecessor.filter(|predecessor| is_active(predecessor)) {
            None => Self::Idle,
            Some(predecessor) if alone.is_some_and(|body| Occupancy::from(body).can_run_beside(predecessor)) => Self::Beside,
            Some(_) => Self::InTurn,
        }
    }
}

pub(crate) struct Occupancy<'container> {
    host: Option<&'container HostConfig>,
    addresses: BTreeSet<(&'container str, String)>,
    mounts: Vec<Mounted<'container>>,
    nodes: Vec<&'container Path>,
    devices: Vec<String>,
}

struct Mounted<'container> {
    source: &'container Path,
    is_read_only: bool,
}

impl<'container> Mounted<'container> {
    fn bind(text: &'container str) -> Option<Self> {
        let (source, target) = text.split_once(':')?;
        let options = target.split_once(':').map_or("", |(_, options)| options);
        Some(Self { source: Path::new(source), is_read_only: options.split(',').any(|option| option == "ro") })
    }

    fn conflicts(&self, other: &Self) -> bool { !(self.is_read_only && other.is_read_only) && paths_overlap(self.source, other.source) }
}

impl<'container> From<&'container ContainerCreateBody> for Occupancy<'container> {
    fn from(body: &'container ContainerCreateBody) -> Self {
        let host = body.host_config.as_ref();
        let networks = body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref());
        let mounts = host.into_iter().flat_map(|host| host.mounts.iter().flatten());
        let mounts = mounts.filter_map(|mount| Some(Mounted { source: mount_source(mount)?, is_read_only: mount.read_only == Some(true) }));
        let binds = host.into_iter().flat_map(|host| host.binds.iter().flatten()).filter_map(|bind| Mounted::bind(bind));
        Self {
            host,
            addresses: addresses(networks),
            mounts: mounts.chain(binds).collect(),
            nodes: host.into_iter().flat_map(mapped).collect(),
            devices: host.map_or_default(|host| requested(host, body.env.as_deref())),
        }
    }
}

impl<'container> From<&'container ContainerInspectResponse> for Occupancy<'container> {
    fn from(container: &'container ContainerInspectResponse) -> Self {
        let host = container.host_config.as_ref();
        let networks = container.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let environment = container.config.as_ref().and_then(|config| config.env.as_deref());
        let mounts = container.mounts.iter().flatten().flat_map(|mount| {
            let is_read_only = mount.rw == Some(false);
            mount_sources(mount).map(move |source| Mounted { source, is_read_only })
        });
        Self { host, addresses: addresses(networks), mounts: mounts.collect(), nodes: host.into_iter().flat_map(mapped).collect(), devices: host.map_or_default(|host| requested(host, environment)) }
    }
}

impl Occupancy<'_> {
    pub(crate) fn conflicts(&self, container: &ContainerInspectResponse) -> bool {
        let current = Occupancy::from(container);
        ports::conflict(self.host, container)
            || !self.addresses.is_disjoint(&current.addresses)
            || iproduct!(&self.mounts, &current.mounts).any(|(next, mounted)| next.conflicts(mounted))
            || self.shares_device(&current)
    }

    fn can_run_beside(&self, container: &ContainerInspectResponse) -> bool {
        let shares_namespace = |host: &HostConfig| host.network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
        let borrows_mounts = self.host.and_then(|host| host.volumes_from.as_ref()).is_some_and(|sources| !sources.is_empty());
        let mut hosts = [self.host, container.host_config.as_ref()].into_iter().flatten();
        is_running(container) && !borrows_mounts && !hosts.any(shares_namespace) && !self.conflicts(container)
    }

    fn shares_device(&self, current: &Occupancy<'_>) -> bool {
        iproduct!(&self.nodes, &current.nodes).any(|(next, mapped)| paths_overlap(next, mapped))
            || !self.nodes.is_empty() && !current.devices.is_empty()
            || !self.devices.is_empty() && !current.nodes.is_empty()
            || iproduct!(&self.devices, &current.devices).any(|(next, requested)| !are_apart(next, requested))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn stops_first(container: &ContainerInspectResponse, change: impl FnOnce(HostConfig) -> HostConfig) -> bool {
    let next = ContainerCreateBody { host_config: Some(change(container.host_config.clone().unwrap_or_default())), ..ContainerCreateBody::default() };
    is_running(container) && Succession::new(Some(&next), Some(container)) == Succession::InTurn
}

fn addresses(networks: Option<&HashMap<String, EndpointSettings>>) -> BTreeSet<(&str, String)> {
    let normal = |address: &str| address.parse::<IpAddr>().map_or_else(|_| address.to_ascii_lowercase(), |address| address.to_canonical().to_string());
    let joined = networks.into_iter().flatten().flat_map(|(network, endpoint)| {
        let assigned = [&endpoint.ip_address, &endpoint.global_ipv6_address, &endpoint.mac_address];
        let reserved = endpoint.ipam_config.iter().flat_map(|config| [&config.ipv4_address, &config.ipv6_address]);
        assigned.into_iter().chain(reserved).flatten().map(move |address| (network.as_str(), address))
    });
    joined.filter(|(_, address)| !address.is_empty()).map(|(network, address)| (network, normal(address))).collect()
}

pub(super) fn paths_overlap(one: &Path, other: &Path) -> bool { one.starts_with(other) || other.starts_with(one) }

fn mount_source(mount: &Mount) -> Option<&Path> {
    let source = mount.source.as_deref().filter(|source| !source.is_empty())?;
    matches!(mount.typ, Some(MountType::VOLUME | MountType::BIND)).then(|| Path::new(source))
}

fn mount_sources(mounted: &MountPoint) -> impl Iterator<Item = &Path> {
    let is_shareable = mounted.typ.as_deref().is_none_or(|typ| matches!(typ, "bind" | "volume"));
    [&mounted.name, &mounted.source].into_iter().filter(move |_| is_shareable).flatten().filter(|source| !source.is_empty()).map(Path::new)
}

pub(super) fn is_same_storage(mount: &Mount, mounted: &MountPoint) -> bool { mount_source(mount).is_some_and(|source| mount_sources(mounted).any(|current| paths_overlap(source, current))) }
