use core::net::IpAddr;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountPoint, MountType};
use itertools::iproduct;
use serde::{Deserialize, Serialize};

use crate::containers::Container;
use crate::devices::{are_apart, mapped, requested};
use crate::ports::{self, PublishedPort};

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::enum_variant_names, reason = "Docker names both orders of an update this way")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Order {
    StartFirst,
    StopFirst,
}

impl Order {
    pub fn between(current: &Container, next: &ContainerCreateBody) -> Option<Self> {
        let (running, host) = (current.inspection.host_config.as_ref(), next.host_config.as_ref());
        let shares_namespace = |host: &HostConfig| host.network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
        let borrows_mounts = |host: &HostConfig| host.volumes_from.as_ref().is_some_and(|sources| !sources.is_empty());
        let is_exclusive = || running.into_iter().chain(host).any(shares_namespace) || host.is_some_and(borrows_mounts) || Occupancy::from(next).conflicts(&current.into());
        current.is_active().then(|| if current.is_running() && !is_exclusive() { Self::StartFirst } else { Self::StopFirst })
    }
}

pub(crate) struct Occupancy<'container> {
    ports: Vec<PublishedPort>,
    addresses: BTreeSet<(&'container str, String)>,
    mounts: Vec<Mounted<'container>>,
    nodes: Vec<&'container Path>,
    devices: Vec<String>,
}

impl<'container> Occupancy<'container> {
    fn new(
        host: Option<&'container HostConfig>,
        environment: Option<&[String]>,
        networks: Option<&'container HashMap<String, EndpointSettings>>,
        ports: impl Iterator<Item = PublishedPort>,
        mounts: impl Iterator<Item = Mounted<'container>>,
    ) -> Self {
        let (nodes, devices) = (host.into_iter().flat_map(mapped).collect(), host.map_or_default(|host| requested(host, environment)));
        Self { ports: ports.collect(), addresses: addresses(networks), mounts: mounts.collect(), nodes, devices }
    }

    pub(crate) fn shares_address(&self, current: &Self) -> bool { !self.addresses.is_disjoint(&current.addresses) }

    pub(crate) fn conflicts(&self, current: &Self) -> bool {
        self.shares_address(current)
            || iproduct!(&self.ports, &current.ports).any(|(next, published)| next.overlaps(published))
            || iproduct!(&self.mounts, &current.mounts).any(|(next, mounted)| next.conflicts(mounted))
            || iproduct!(&self.nodes, &current.nodes).any(|(next, mapped)| paths_overlap(next, mapped))
            || iproduct!(&self.devices, &current.devices).any(|(next, requested)| !are_apart(next, requested))
            || !self.nodes.is_empty() && !current.devices.is_empty()
            || !self.devices.is_empty() && !current.nodes.is_empty()
    }
}

impl<'container> From<&'container ContainerCreateBody> for Occupancy<'container> {
    fn from(body: &'container ContainerCreateBody) -> Self {
        let host = body.host_config.as_ref();
        let networks = body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref());
        let mounts = host.into_iter().flat_map(|host| host.mounts.iter().flatten());
        let mounts = mounts.filter_map(|mount| Some(Mounted::new(mount_source(mount)?, mount.read_only == Some(true), Some(mount))));
        let binds = host.into_iter().flat_map(|host| host.binds.iter().flatten()).filter_map(|bind| Mounted::bind(bind));
        Self::new(host, body.env.as_deref(), networks, ports::requested(host), mounts.chain(binds))
    }
}

impl<'container> From<&'container Container> for Occupancy<'container> {
    fn from(container: &'container Container) -> Self {
        let (inspection, host) = (&container.inspection, container.inspection.host_config.as_ref());
        let networks = inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let environment = inspection.config.as_ref().and_then(|config| config.env.as_deref());
        let stated = |mounted: &MountPoint| {
            let destination = mounted.destination.as_deref().map(Path::new);
            host.and_then(|host| host.mounts.as_deref()).unwrap_or_default().iter().find(|mount| mount.target.as_deref().map(Path::new) == destination)
        };
        let mounts = inspection.mounts.iter().flatten().flat_map(|mounted| mount_sources(mounted).map(move |source| Mounted::new(source, mounted.rw == Some(false), stated(mounted))));
        Self::new(host, environment, networks, container.occupied(), mounts)
    }
}

struct Mounted<'container> {
    source: Cow<'container, Path>,
    is_read_only: bool,
}

impl<'container> Mounted<'container> {
    fn new(source: &'container Path, is_read_only: bool, stated: Option<&'container Mount>) -> Self {
        let subpath = stated.and_then(|mount| mount.volume_options.as_ref()?.subpath.as_deref());
        let has_writable_submounts = stated.and_then(|mount| mount.bind_options.as_ref()?.read_only_non_recursive) == Some(true);
        Self { source: subpath.map_or(Cow::Borrowed(source), |subpath| Cow::Owned(source.join(subpath))), is_read_only: is_read_only && !has_writable_submounts }
    }

    fn bind(text: &'container str) -> Option<Self> {
        let (source, target) = text.split_once(':')?;
        let options = target.split_once(':').map_or("", |(_, options)| options);
        Some(Self::new(Path::new(source), options.split(',').any(|option| option == "ro"), None))
    }

    fn conflicts(&self, other: &Self) -> bool { !(self.is_read_only && other.is_read_only) && paths_overlap(&self.source, &other.source) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn paths_overlap(one: &Path, other: &Path) -> bool { one.starts_with(other) || other.starts_with(one) }
pub(crate) fn is_same_storage(mount: &Mount, mounted: &MountPoint) -> bool { mount_source(mount).is_some_and(|source| mount_sources(mounted).any(|current| paths_overlap(source, current))) }

fn addresses(networks: Option<&HashMap<String, EndpointSettings>>) -> BTreeSet<(&str, String)> {
    let normal = |address: &str| address.parse::<IpAddr>().map_or_else(|_| address.to_ascii_lowercase(), |address| address.to_canonical().to_string());
    let joined = networks.into_iter().flatten().flat_map(|(network, endpoint)| {
        let assigned = [&endpoint.ip_address, &endpoint.global_ipv6_address, &endpoint.mac_address];
        let reserved = endpoint.ipam_config.iter().flat_map(|config| [&config.ipv4_address, &config.ipv6_address]);
        assigned.into_iter().chain(reserved).flatten().map(move |address| (network.as_str(), address))
    });
    joined.filter(|(_, address)| !address.is_empty()).map(|(network, address)| (network, normal(address))).collect()
}

fn mount_source(mount: &Mount) -> Option<&Path> {
    let source = mount.source.as_deref().filter(|source| !source.is_empty())?;
    matches!(mount.typ, Some(MountType::VOLUME | MountType::BIND)).then(|| Path::new(source))
}

fn mount_sources(mounted: &MountPoint) -> impl Iterator<Item = &Path> {
    let is_shareable = mounted.typ.as_deref().is_none_or(|typ| matches!(typ, "bind" | "volume"));
    [&mounted.name, &mounted.source].into_iter().filter(move |_| is_shareable).flatten().filter(|source| !source.is_empty()).map(Path::new)
}
