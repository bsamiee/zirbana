use core::net::IpAddr;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, MountPoint, MountType};
use itertools::Itertools;
use uuid::Uuid;

use crate::containers::{auto_removes, is_active, is_running, ports};
use crate::devices::identity;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Occupancy<'held> {
    host: Option<&'held HostConfig>,
    networks: Option<&'held HashMap<String, EndpointSettings>>,
    storage: Option<Vec<(Option<MountType>, Option<&'held str>, bool)>>,
}

impl<'held> From<&'held ContainerCreateBody> for Occupancy<'held> {
    fn from(body: &'held ContainerCreateBody) -> Self {
        let mounts = body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(|mount| (mount.typ, mount.source.as_deref(), mount.read_only == Some(true)));
        let binds = body.host_config.iter().flat_map(|host| host.binds.iter().flatten()).filter_map(|bind| {
            let (source, target) = bind.split_once(':')?;
            let options = target.split_once(':').map_or("", |(_, options)| options);
            Some((Some(if source.starts_with('/') { MountType::BIND } else { MountType::VOLUME }), Some(source), options.split(',').any(|option| option == "ro")))
        });
        Self { host: body.host_config.as_ref(), networks: body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref()), storage: Some(mounts.chain(binds).collect()) }
    }
}

impl<'held> From<&'held ContainerInspectResponse> for Occupancy<'held> {
    fn from(held: &'held ContainerInspectResponse) -> Self {
        let mount = |mount: &'held MountPoint| {
            let typ = mount.typ.as_deref().and_then(|typ| typ.parse::<MountType>().ok());
            (typ, if typ == Some(MountType::VOLUME) { mount.name.as_deref() } else { mount.source.as_deref() }, mount.rw == Some(false))
        };
        Self {
            host: held.host_config.as_ref(),
            networks: held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()),
            storage: held.mounts.as_ref().map(|mounts| mounts.iter().map(mount).collect()),
        }
    }
}

impl Occupancy<'_> {
    pub(crate) fn conflicts(&self, held: &ContainerInspectResponse) -> bool {
        let settings = held.network_settings.as_ref();
        let published = self.host.and_then(|host| host.port_bindings.as_ref());
        let bound = [settings.and_then(|settings| settings.ports.as_ref()), held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())];
        let attached = settings.and_then(|settings| settings.networks.as_ref());
        let same_address = self.networks.into_iter().flatten().any(|(network, next)| attached.and_then(|networks| networks.get(network)).is_some_and(|endpoint| reserves_same_address(next, endpoint)));
        let same_storage = held
            .mounts
            .as_deref()
            .zip(self.storage.as_ref())
            .is_none_or(|(held, next)| next.iter().any(|&(typ, source, read_only)| held.iter().any(|held| !(read_only && held.rw == Some(false)) && is_same_storage(typ, source, held))));
        same_address
            || same_storage
            || held.host_config.as_ref().zip(self.host).is_some_and(|(held, next)| shares_device(held, next))
            || bound.into_iter().any(|bound| ports::conflict(published, bound))
    }

    pub(super) fn can_run_beside(&self, held: &ContainerInspectResponse) -> bool {
        let shares_namespace = |host: &HostConfig| host.network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
        let inherits_mounts = |host: &HostConfig| host.volumes_from.as_ref().is_some_and(|from| !from.is_empty()) || host.binds.as_ref().is_some_and(|binds| !binds.is_empty());
        let mut hosts = [held.host_config.as_ref(), self.host].into_iter().flatten();
        is_running(held) && !hosts.any(|host| auto_removes(Some(host)) || shares_namespace(host) || inherits_mounts(host)) && !self.conflicts(held)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn must_stop_before(current: &ContainerInspectResponse, next: &ContainerInspectResponse) -> bool { current.id != next.id && is_active(current) && !Occupancy::from(next).can_run_beside(current) }

fn reserves_same_address(next: &EndpointSettings, held: &EndpointSettings) -> bool {
    let requested = next.ipam_config.as_ref();
    let same = |wanted: Option<&str>, live: Option<&str>| {
        wanted.filter(|wanted| !wanted.is_empty()).zip(live).is_some_and(|(wanted, live)| match (wanted.parse::<IpAddr>(), live.parse::<IpAddr>()) {
            (Ok(wanted), Ok(live)) => wanted == live,
            _ => wanted.eq_ignore_ascii_case(live),
        })
    };
    same(requested.and_then(|config| config.ipv4_address.as_deref()), held.ip_address.as_deref())
        || same(requested.and_then(|config| config.ipv6_address.as_deref()), held.global_ipv6_address.as_deref())
        || same(next.mac_address.as_deref(), held.mac_address.as_deref())
}

fn shares_device(held: &HostConfig, next: &HostConfig) -> bool {
    fn identities(ids: &[String]) -> Option<BTreeSet<(&str, Uuid)>> { ids.iter().map(|device| identity(device)).collect() }
    let requests = |host: &HostConfig| host.device_requests.as_ref().is_some_and(|devices| !devices.is_empty());
    let mapped = |host: &HostConfig| host.devices.as_ref().is_some_and(|devices| !devices.is_empty());
    let separate = |one: &BTreeSet<(&str, Uuid)>, other: &BTreeSet<(&str, Uuid)>| one.is_disjoint(other) && one.iter().chain(other).map(|(kind, _)| kind).all_equal();
    mapped(held) && (mapped(next) || requests(next))
        || mapped(next) && requests(held)
        || held.device_requests.iter().flatten().cartesian_product(next.device_requests.iter().flatten()).any(|(held, next)| match (held.device_ids.as_deref(), next.device_ids.as_deref()) {
            (Some(held @ [_, ..]), Some(next @ [_, ..])) => identities(held).zip(identities(next)).is_none_or(|(held, next)| !separate(&held, &next)),
            _ => true,
        })
}

pub(super) fn is_same_storage(typ: Option<MountType>, source: Option<&str>, held: &MountPoint) -> bool {
    source.is_some_and(|source| match typ {
        Some(MountType::VOLUME) => held.name.as_deref() == Some(source),
        Some(MountType::BIND) => held.source.as_ref().is_some_and(|held| Path::new(source).starts_with(held) || Path::new(held).starts_with(source)),
        _ => false,
    })
}
