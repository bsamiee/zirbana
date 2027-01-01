use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use url::Host;
use zirbana::filesystem::{self, SharedFilesystem, Source};
use zirbana::machine::Machine;
use zirbana::machine::assets::Disk;
use zirbana::network::Vpc;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_reachability::networks::{self, Attachment, Carrier, Interface, Network, NetworkIdentity, Reach, Topology};
use zirbana_reachability::paths::{self, Binding, Encryption, Namespace, Path, Server, Transport, Unreachable};
use zirbana_reachability::rules;
use zirbana_volumes::server::PORT;
use zirbana_volumes::{Authentication, Export, Version};

use super::hosts::routes;
use super::{Connectivity, first};
use crate::DeploymentError;
use crate::errors::refused;
use crate::state::volumes::{StoredVolume, VolumeEntry};
use crate::state::work::filesystems::{HostedFilesystem, MountTarget, Security, SubnetReference};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct MountPath {
    pub path: Path<Address>,
    pub export: Option<Export>,
    pub target: Option<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ports(transport: Transport, host: Option<Host>) -> BTreeMap<String, paths::Endpoint> { BTreeMap::from([("nfs".to_owned(), paths::Endpoint { transport, host, port: Some(PORT), .. })]) }

// --- [CLIENTS]

impl Connectivity<'_> {
    pub(crate) fn mounting(&self, filesystem: &Id<{ Kind::SharedFilesystem }>) -> BTreeSet<Id<{ Kind::Machine }>> {
        let placed = self.placement.resources.volumes.iter().filter(|volume| {
            let current = self.state.volumes.in_place(volume);
            [volume.shared_filesystem(), current.shared_filesystem()].contains(&Some(filesystem))
        });
        let placed = placed.flat_map(|volume| volume.on.0.keys().cloned());
        let volumes = &self.state.volumes;
        let is_there = |volume: &StoredVolume| volume.shared_filesystem() == Some(filesystem);
        let has_left = |volume: &VolumeEntry<'_>| volumes.moves.get(volume.key).is_some_and(|moving| is_there(&moving.beside));
        let held = volumes.places().filter(|volume| is_there(volume)).chain(volumes.iter().filter(has_left));
        let machines = placed.chain(held.flat_map(|volume| volume.stored.on.iter().cloned())).filter_map(|target| target.try_as_machine_ref().cloned());
        machines.filter(|client| self.find::<Machine>(client).is_some()).collect()
    }

    pub(crate) fn client_addresses(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, client: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let Some(filesystem::Server::Machine(on)) = self.environment.filesystem_server(filesystem) else { return BTreeSet::new() };
        let sources = self.paths_to_disk(&on, client).into_iter().flatten().flat_map(|path| {
            let local = (path.route.carrier == Carrier::Loopback).then_some(IpAddr::V4(Ipv4Addr::LOCALHOST));
            let single = path.route.from.into_iter().flatten().filter(|source| source.prefix_len() == source.max_prefix_len());
            single.map(|source| source.addr()).chain(local)
        });
        sources.collect()
    }
}

// --- [DISKS]

impl<'run> Connectivity<'run> {
    pub(crate) fn served_disks(&self) -> impl Iterator<Item = (&'run SharedFilesystem, &'run Disk)> {
        self.environment.shared_filesystems.iter().filter_map(move |filesystem| if let Source::Nfs { disk } = &filesystem.source { Some((filesystem, self.find(disk)?)) } else { None })
    }

    pub(crate) fn security(&self, server: &Id<{ Kind::Machine }>) -> Security {
        let (recorded, is_alone) = (self.state.exports_on(server.name()).next().map(|export| export.work.security), self.hosts.hosts().nth(1).is_none());
        recorded.unwrap_or(if is_alone || self.is_meshed(server) { Security::Mesh } else { Security::Mutual })
    }

    pub(crate) fn is_meshed(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.interfaces(machine).iter().any(|interface| interface.network.is_encrypted()) }

    pub(super) fn file_openings(&self, server: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (Vec<NonZero<u16>>, BTreeSet<(SocketAddr, rules::Source)>)> {
        self.served_disks().filter(move |(_, disk)| disk.on == *server).map(move |(filesystem, disk)| {
            let paths = self.mounting(&filesystem.id).into_iter().filter_map(|client| self.paths_to_disk(&disk.on, &client).ok()).flatten().collect_vec();
            (vec![PORT], paths.iter().flat_map(Path::openings).collect())
        })
    }

    fn paths_to_disk(&self, on: &Id<{ Kind::Machine }>, client: &Id<{ Kind::Machine }>) -> Result<NEVec<Path<Address>>, Unreachable> {
        let interfaces = self.interfaces(on).iter();
        let (transport, bindings) = match self.security(on) {
            Security::Mesh => (Transport::Plain, iter::once(Binding::Loopback).chain(interfaces.filter(|interface| interface.network.is_encrypted()).map(Binding::from)).collect_vec()),
            Security::Mutual => (Transport::Tls(self.state.authority().unwrap_or_else(|| paths::Trust::Authority(String::new()))), interfaces.map(Binding::from).collect()),
        };
        let server = Server::listening(Some(on.into()), bindings, &ports(transport, None));
        self.hosts.paths(&self.caller(client.into(), Namespace::Host), &server)
    }
}

// --- [PATHS]

impl Connectivity<'_> {
    pub(crate) fn mount_path(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, client: &Id<{ Kind::Machine }>) -> Result<MountPath, DeploymentError> {
        let address = Address::from(filesystem);
        match self.environment.filesystem_server(filesystem).ok_or_else(|| refused(&address, "is not declared"))? {
            filesystem::Server::Machine(on) => {
                let path = self.paths_to_disk(&on, client)?.into_iter().min_by_key(|path| path.route.reach() == Reach::Mesh);
                let host = path.as_ref().and_then(|path| path.endpoints.values().next()?.host.clone());
                let (path, host) = path.zip(host).ok_or_else(|| refused(&address, format!("waits for an address of {on}, which reported none yet")))?;
                let exported = self.state.export(&address).map(|export| {
                    let transport = match export.work.security {
                        Security::Mesh => zirbana_volumes::Transport::Plain { network: zirbana_volumes::Network::Mesh },
                        Security::Mutual => zirbana_volumes::Transport::Rpc { authentication: Authentication::Mutual, authority: None },
                    };
                    Export { host, path: export.disk.directory.display().to_string(), version: Version::V4_2, transport, .. }
                });
                Ok(MountPath { path, export: exported, target: Some((&on).into()) })
            }
            filesystem::Server::External(location) => {
                let server = Server::listening(None, [Binding::Internet { admits: None }], &ports(Transport::Plain, Some(location.host.clone())));
                let path = first(self.hosts.paths(&self.caller(client.into(), Namespace::Host), &server)?);
                let network = if path.encryption() == Encryption::Mesh { zirbana_volumes::Network::Mesh } else { zirbana_volumes::Network::Open };
                let transport = zirbana_volumes::Transport::Plain { network };
                let export = Export { host: location.host.clone(), path: location.path.to_string(), version: Version::Negotiated, transport, .. };
                Ok(MountPath { path, export: Some(export), target: None })
            }
            filesystem::Server::Supplier => {
                let machine = self.require::<Machine>(client)?;
                let zone = machine.capacity.provider_scope().and_then(|scope| scope.zone);
                let nearest = self.supplied_paths(&address, machine).into_iter().min_by_key(|MountPath { path, export, .. }| {
                    let is_apart = export.as_ref().and_then(|export| export.locality.zone.as_deref()) != zone;
                    (is_apart, path.route.reach())
                });
                nearest.ok_or_else(|| refused(&address.child(Segment::Machine(client.name().clone())), format!("no private network connects it with a recorded address of {address}")))
            }
        }
    }
}

// --- [SUPPLIERS]

impl Connectivity<'_> {
    fn supplied_paths(&self, filesystem: &Address, client: &Machine) -> Vec<MountPath> {
        let state = self.state;
        let joined = state.work_of::<HostedFilesystem>(filesystem).and_then(|work| Some((work.network.as_ref()?, None)));
        let own = state.outputs::<HostedFilesystem>(filesystem).into_iter().flat_map(|hosted| &hosted.details.exports);
        let own = own.map(|export| (None, export, joined));
        let recorded = state.records.keys().filter(|address| filesystem.contains(address)).filter_map(|address| {
            let subnet = match &state.work_of::<MountTarget>(address)?.subnet {
                SubnetReference::Declared { network, cidr } => Some((network, Some(*cidr))),
                SubnetReference::Existing(_) => None,
            };
            Some((Some(address.clone()), &state.outputs::<MountTarget>(address)?.details, subnet))
        });
        let reached = own.chain(recorded).filter_map(|(target, export, subnet)| {
            let path = self.path_to_export(target.as_ref().unwrap_or(filesystem), export, subnet, client)?;
            Some(MountPath { path, export: Some(export.clone()), target })
        });
        reached.collect()
    }

    fn path_to_export(&self, id: &Address, export: &Export, subnet: Option<(&Id<{ Kind::Network }>, Option<IpNet>)>, client: &Machine) -> Option<Path<Address>> {
        let (ip, caller) = (export.address()?, self.caller((&client.id).into(), Namespace::Host));
        let transport = if matches!(export.transport, zirbana_volumes::Transport::Plain { .. }) { Transport::Plain } else { Transport::Tls(paths::Trust::Public) };
        let (hosts, interface) = match subnet {
            Some((network, range)) => {
                let declared = self.find::<Vpc>(network)?;
                let mut networks = self.hosts.hosts().flat_map(|host| &host.interfaces).map(|interface| &interface.network);
                let network = networks.find(|joined| !joined.is_encrypted() && joined.name == declared.id.name().as_ref()).cloned()?;
                let routes = declared.subnets.iter().find(|subnet| Some(subnet.cidr) == range).map_or_default(|subnet| routes(declared, subnet));
                (self.hosts.hosts().cloned().collect_vec(), Interface { routes, ..Interface::<Address>::new(network, Attachment { range: range.unwrap_or_else(|| ip.into()), address: Some(ip) }) })
            }
            None => {
                let identity = export.locality.network.as_deref().map(|network| NetworkIdentity::cloud(id.root().to_string(), network));
                let network = Network { name: id.to_string(), declared_by: String::new(), identity, .. };
                let interface = |ip: IpAddr| Interface::new(network.clone(), ip.into());
                let near = self.hosts.host(&caller.host).map(|host| {
                    let addresses = host.addresses.iter().copied().filter(|address| networks::is_private(*address) && address.is_ipv4() == ip.is_ipv4());
                    networks::Host { interfaces: addresses.map(interface).collect(), ..host.clone() }
                });
                (near.into_iter().collect(), interface(ip))
            }
        };
        let (attachment, target) = (interface.attachment, networks::Host { id: id.clone(), interfaces: vec![interface], .. });
        let server = Server::listening(Some(id.clone()), [Binding::Address { address: attachment, admits: None }], &ports(transport, None));
        Topology::new(hosts.into_iter().chain([target])).paths(&caller, &server).ok().map(first)
    }
}
