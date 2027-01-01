use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeSet;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEBTreeMap, NEVec};
use url::Host;
use zirbana::filesystem::{self, SharedFilesystem, Source};
use zirbana::machine::Machine;
use zirbana::machine::assets::Disk;
use zirbana::network::Vpc;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana_reachability::networks::{self, Attachment, Carrier, Interface, Network, NetworkIdentity, Reach, Topology};
use zirbana_reachability::paths::{self, Binding, Encryption, Namespace, Path, Server, Transport, Unreachable};
use zirbana_reachability::rules;
use zirbana_volumes::server::PORT;
use zirbana_volumes::{Authentication, Export, Version};

use super::hosts::routes;
use super::{Connectivity, first};
use crate::DeploymentError;
use crate::containers::volumes;
use crate::errors::refused;
use crate::state::volumes::{StoredVolume, VolumeEntry};
use crate::state::work::filesystems::{DiskExport, HostedFilesystem, MountTarget, Security, SubnetReference};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct MountPath {
    pub path: Path<Address>,
    pub export: Option<Export>,
    pub target: Option<Address>,
}

struct Target<'state> {
    address: Option<Address>,
    export: &'state Export,
    subnet: Option<(&'state Id<{ Kind::Network }>, Option<IpNet>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ports(transport: Transport, hostname: Option<Host>) -> NEBTreeMap<String, paths::Port> { NEBTreeMap::new("nfs".to_owned(), paths::Port { transport, hostname, number: Some(PORT) }) }

// --- [CLIENTS]

impl Connectivity<'_> {
    pub(crate) fn mounting(&self, filesystem: &Id<{ Kind::SharedFilesystem }>) -> BTreeSet<Id<{ Kind::Machine }>> {
        let placed = self.placement.resources.volumes.iter().filter(|volume| {
            let current = volumes::in_place(&self.state.volumes, volume);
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
        let exported = self.state.records.values().filter(|record| record.outputs_of::<DiskExport>().is_some());
        let mut recorded = exported.filter_map(|record| record.work_of::<DiskExport>()).filter(|export| export.on == *server).map(|export| export.security);
        let is_alone = self.hosts.hosts().nth(1).is_none();
        recorded.next().unwrap_or(if is_alone || self.is_meshed(server) { Security::Mesh } else { Security::Mutual })
    }

    pub(crate) fn is_meshed(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.interfaces(machine).iter().any(|interface| interface.network.is_encrypted()) }

    pub(crate) fn file_identities(&self) -> BTreeSet<Id<{ Kind::Machine }>> {
        let encrypted = self.served_disks().filter(|(_, disk)| self.security(&disk.on) == Security::Mutual);
        encrypted.flat_map(|(filesystem, disk)| self.mounting(&filesystem.id).into_iter().chain([disk.on.clone()])).collect()
    }

    pub(super) fn file_openings(&self, server: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (Vec<NonZero<u16>>, BTreeSet<(SocketAddr, rules::Source)>)> {
        self.served_disks().filter(move |(_, disk)| disk.on == *server).map(move |(filesystem, disk)| {
            let paths = self.mounting(&filesystem.id).into_iter().filter_map(|client| self.paths_to_disk(&disk.on, &client).ok()).flatten().collect_vec();
            (vec![PORT], paths.iter().flat_map(Path::openings).collect())
        })
    }

    fn disk_server(&self, on: &Id<{ Kind::Machine }>) -> Server<Address, EnvironmentAddress> {
        let (transport, local) = match self.security(on) {
            Security::Mesh => (Transport::Plain, Some(Binding::Loopback)),
            Security::Mutual => (Transport::Tls(self.state.authority().unwrap_or_else(|| paths::Trust::Authority(String::new()))), None),
        };
        let is_everywhere = local.is_none();
        let interfaces = self.interfaces(on).iter().filter(|interface| is_everywhere || interface.network.is_encrypted());
        Server::listening(Some(on.into()), local.into_iter().chain(interfaces.map(Binding::from)), &ports(transport, None))
    }

    fn paths_to_disk(&self, on: &Id<{ Kind::Machine }>, client: &Id<{ Kind::Machine }>) -> Result<NEVec<Path<Address>>, Unreachable> {
        self.hosts.paths(&self.caller(client.into(), Namespace::Host), &self.disk_server(on))
    }
}

// --- [PATHS]

impl Connectivity<'_> {
    pub(crate) fn mount_path(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, client: &Id<{ Kind::Machine }>) -> Result<MountPath, DeploymentError> {
        let address = Address::from(filesystem);
        match self.environment.filesystem_server(filesystem).ok_or_else(|| refused(&address, "is not declared"))? {
            filesystem::Server::Machine(on) => {
                let path = self.paths_to_disk(&on, client)?.into_iter().min_by_key(|path| path.route.reach() == Reach::Mesh);
                let host = path.as_ref().and_then(|path| path.endpoints.values().next()?.socket.as_ref()).map(|socket| socket.host.clone());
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
                let targets = self.mount_targets(&address);
                let reached = targets.iter().filter_map(|target| self.path_to_target(&address, target, machine).ok().map(|path| (target, path)));
                let zone = machine.capacity.provider_scope().and_then(|scope| scope.zone);
                let nearest = reached.min_by_key(|(target, path)| (target.export.locality.zone.as_deref() != zone, path.route.reach()));
                let unreached = || refused(&address.child(Segment::Machine(client.name().clone())), format!("no private network connects it with a recorded address of {address}"));
                nearest.map(|(target, path)| MountPath { path, export: Some(target.export.clone()), target: target.address.clone() }).ok_or_else(unreached)
            }
        }
    }
}

// --- [SUPPLIERS]

impl<'run> Connectivity<'run> {
    fn mount_targets(&self, filesystem: &Address) -> Vec<Target<'run>> {
        let state = self.state;
        let joined = state.work_of::<HostedFilesystem>(filesystem).and_then(|work| Some((work.network.as_ref()?, None)));
        let own = state.outputs::<HostedFilesystem>(filesystem).into_iter().flat_map(|hosted| &hosted.details.exports);
        let own = own.map(|export| Target { address: None, export, subnet: joined });
        let recorded = state.records.keys().filter(|address| filesystem.contains(address)).filter_map(|address| {
            let subnet = match &state.work_of::<MountTarget>(address)?.subnet {
                SubnetReference::Declared { network, cidr } => Some((network, Some(*cidr))),
                SubnetReference::Existing(_) => None,
            };
            Some(Target { address: Some(address.clone()), export: &state.outputs::<MountTarget>(address)?.details, subnet })
        });
        own.chain(recorded).collect()
    }

    fn path_to_target(&self, filesystem: &Address, Target { address, export, subnet }: &Target<'_>, client: &Machine) -> Result<Path<Address>, DeploymentError> {
        let (id, caller) = (address.clone().unwrap_or_else(|| filesystem.clone()), self.caller((&client.id).into(), Namespace::Host));
        let ip = export.address().ok_or_else(|| refused(&id, format!("its supplier names it `{}` and no address", export.host)))?;
        let transport = if matches!(export.transport, zirbana_volumes::Transport::Plain { .. }) { Transport::Plain } else { Transport::Tls(paths::Trust::Public) };
        let (hosts, interface) = match subnet {
            Some((network, range)) => {
                let declared = self.require::<Vpc>(*network).map_err(|undeclared| DeploymentError::from(undeclared).at(id.clone()))?;
                let mut networks = self.hosts.hosts().flat_map(|host| &host.interfaces).map(|interface| &interface.network);
                let network = networks.find(|joined| !joined.is_encrypted() && joined.name == declared.id.name().as_ref()).cloned();
                let network = network.ok_or_else(|| refused(&id, format!("no machine has an address in {} yet", declared.id)))?;
                let routes = declared.subnets.iter().find(|subnet| Some(subnet.cidr) == *range).map_or_default(|subnet| routes(declared, subnet));
                (self.hosts.hosts().cloned().collect_vec(), Interface { routes, ..Interface::<Address>::new(network, Attachment { range: range.unwrap_or_else(|| ip.into()), address: Some(ip) }) })
            }
            None => {
                let identity = export.locality.network.as_deref().map(|network| NetworkIdentity::cloud(id.root().to_string(), network));
                let network = Network { name: id.to_string(), declared_by: String::new(), identity, .. };
                let interface = |ip: IpAddr| Interface::new(network.clone(), Attachment { range: ip.into(), address: Some(ip) });
                let near = self.hosts.host(&caller.host).map(|host| {
                    let addresses = host.addresses.iter().copied().filter(|address| networks::is_private(*address) && address.is_ipv4() == ip.is_ipv4());
                    networks::Host { interfaces: addresses.map(interface).collect(), ..host.clone() }
                });
                (near.into_iter().collect(), interface(ip))
            }
        };
        let (attachment, target) = (interface.attachment, networks::Host { id: id.clone(), addresses: [ip].into(), interfaces: vec![interface], .. });
        let server = Server::listening(Some(id), [Binding::Address { address: attachment, admits: None }], &ports(transport, None));
        let paths = Topology::new(hosts.into_iter().chain([target])).paths(&caller, &server)?;
        Ok(first(paths))
    }
}
