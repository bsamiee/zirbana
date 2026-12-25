use core::net::IpAddr;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, MountPoint, MountType};
use itertools::iproduct;

use crate::containers::{auto_removes, is_running, ports};
use crate::devices::{are_apart, mapped, requested};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Occupancy<'held> {
    host: Option<&'held HostConfig>,
    addresses: BTreeSet<(&'held str, String)>,
    mounts: Vec<Mounted<'held>>,
    nodes: Vec<&'held Path>,
    devices: Vec<String>,
}

struct Mounted<'held> {
    storage: Storage<'held>,
    is_read_only: bool,
}

#[derive(Clone, Copy)]
enum Storage<'held> {
    Volume(&'held str),
    Files(&'held Path),
}

impl<'held> Storage<'held> {
    fn stated(typ: Option<MountType>, source: Option<&'held str>) -> Option<Self> {
        let source = source.filter(|source| !source.is_empty())?;
        match typ? {
            MountType::VOLUME => Some(Self::Volume(source)),
            MountType::BIND => Some(Self::Files(Path::new(source))),
            _ => None,
        }
    }

    fn mounted(held: &'held MountPoint) -> impl Iterator<Item = Self> {
        let is_shareable = held.typ.as_deref().is_none_or(|typ| matches!(typ, "bind" | "volume"));
        let sources = [(MountType::VOLUME, held.name.as_deref()), (MountType::BIND, held.source.as_deref())];
        sources.into_iter().filter(move |_| is_shareable).filter_map(|(typ, source)| Self::stated(Some(typ), source))
    }

    fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Self::Volume(one), Self::Volume(other)) => one == other,
            (Self::Files(one), Self::Files(other)) => are_nested(one, other),
            (Self::Volume(_), Self::Files(_)) | (Self::Files(_), Self::Volume(_)) => false,
        }
    }
}

impl<'held> Mounted<'held> {
    fn bind(text: &'held str) -> Option<Self> {
        let (source, target) = text.split_once(':')?;
        let options = target.split_once(':').map_or("", |(_, options)| options);
        let typ = if source.starts_with('/') { MountType::BIND } else { MountType::VOLUME };
        let storage = Storage::stated(Some(typ), Some(source))?;
        Some(Self { storage, is_read_only: options.split(',').any(|option| option == "ro") })
    }

    fn conflicts(&self, other: &Self) -> bool { !(self.is_read_only && other.is_read_only) && self.storage.overlaps(other.storage) }
}

impl<'held> From<&'held ContainerCreateBody> for Occupancy<'held> {
    fn from(body: &'held ContainerCreateBody) -> Self {
        let host = body.host_config.as_ref();
        let networks = body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref());
        let mounts = host.into_iter().flat_map(|host| host.mounts.iter().flatten()).filter_map(|mount| {
            let storage = Storage::stated(mount.typ, mount.source.as_deref())?;
            Some(Mounted { storage, is_read_only: mount.read_only == Some(true) })
        });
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

impl<'held> From<&'held ContainerInspectResponse> for Occupancy<'held> {
    fn from(held: &'held ContainerInspectResponse) -> Self {
        let host = held.host_config.as_ref();
        let networks = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let environment = held.config.as_ref().and_then(|config| config.env.as_deref());
        let mounts = held.mounts.iter().flatten().flat_map(|mount| {
            let is_read_only = mount.rw == Some(false);
            Storage::mounted(mount).map(move |storage| Mounted { storage, is_read_only })
        });
        Self { host, addresses: addresses(networks), mounts: mounts.collect(), nodes: host.into_iter().flat_map(mapped).collect(), devices: host.map_or_default(|host| requested(host, environment)) }
    }
}

impl Occupancy<'_> {
    pub(crate) fn conflicts(&self, held: &ContainerInspectResponse) -> bool {
        let current = Occupancy::from(held);
        ports::conflict(self.host, held)
            || !self.addresses.is_disjoint(&current.addresses)
            || iproduct!(&self.mounts, &current.mounts).any(|(next, mounted)| next.conflicts(mounted))
            || self.shares_device(&current)
    }

    pub(super) fn can_run_beside(&self, held: &ContainerInspectResponse) -> bool {
        let shares_namespace = |host: &HostConfig| host.network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
        let is_exclusive = |host: &HostConfig| auto_removes(Some(host)) || shares_namespace(host);
        let borrows_mounts = self.host.and_then(|host| host.volumes_from.as_ref()).is_some_and(|sources| !sources.is_empty());
        let mut hosts = [self.host, held.host_config.as_ref()].into_iter().flatten();
        is_running(held) && !borrows_mounts && !hosts.any(is_exclusive) && !self.conflicts(held)
    }

    fn shares_device(&self, held: &Occupancy<'_>) -> bool {
        iproduct!(&self.nodes, &held.nodes).any(|(next, held)| are_nested(next, held))
            || !self.nodes.is_empty() && !held.devices.is_empty()
            || !self.devices.is_empty() && !held.nodes.is_empty()
            || iproduct!(&self.devices, &held.devices).any(|(next, held)| !are_apart(next, held))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn stops_first(held: &ContainerInspectResponse, change: impl FnOnce(HostConfig) -> HostConfig) -> bool {
    let host = change(held.host_config.clone().unwrap_or_default());
    let environment = held.config.as_ref().and_then(|config| config.env.as_deref());
    let next = Occupancy { host: Some(&host), addresses: BTreeSet::new(), nodes: mapped(&host).collect(), devices: requested(&host, environment), ..Occupancy::from(held) };
    is_running(held) && !next.can_run_beside(held)
}

fn addresses(networks: Option<&HashMap<String, EndpointSettings>>) -> BTreeSet<(&str, String)> {
    let normal = |address: &str| address.parse::<IpAddr>().map_or_else(|_| address.to_ascii_lowercase(), |address| address.to_canonical().to_string());
    let held = networks.into_iter().flatten().flat_map(|(network, endpoint)| {
        let assigned = [&endpoint.ip_address, &endpoint.global_ipv6_address, &endpoint.mac_address];
        let reserved = endpoint.ipam_config.iter().flat_map(|config| [&config.ipv4_address, &config.ipv6_address]);
        assigned.into_iter().chain(reserved).flatten().map(move |address| (network.as_str(), address))
    });
    held.filter(|(_, address)| !address.is_empty()).map(|(network, address)| (network, normal(address))).collect()
}

fn are_nested(one: &Path, other: &Path) -> bool { one.starts_with(other) || other.starts_with(one) }

pub(super) fn is_same_storage(typ: Option<MountType>, source: Option<&str>, held: &MountPoint) -> bool {
    Storage::stated(typ, source).is_some_and(|next| Storage::mounted(held).any(|held| next.overlaps(held)))
}
