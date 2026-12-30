use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEVec, NonEmptyIterator};
use url::Host;
use zirbana::filesystem::{ExportLocation, Server as FileServer, SharedFilesystem, Source};
use zirbana::machine::Machine;
use zirbana::machine::assets::Disk;
use zirbana::network::{Subnet, Vpc};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana_reachability::networks::{self, Attachment, Interface, Network, NetworkIdentity, Opening, Topology};
use zirbana_reachability::paths::{self, Audience, Binding, Caller, Listener, Namespace, Path, Reach, Route, Server, Transport};
use zirbana_volumes::Export;
use zirbana_volumes::server::PORT;

use super::hosts::routes;
use super::{Connectivity, PathError};
use crate::DeploymentError;
use crate::containers::volumes;
use crate::errors::refused;
use crate::state::volumes::{NamedStorage, NamedVolume};
use crate::state::work::filesystems::{DiskExport, HostedFilesystem, MountTarget, NetworkReference, Security, Service, SubnetReference};
use crate::state::work::{Resource, Settled};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct MountPath {
    pub path: Path<Address>,
    pub host: Host,
    pub target: Option<Address>,
}

struct Target<'state> {
    address: Option<Address>,
    export: &'state Export,
    subnet: Option<(&'state Id<{ Kind::Network }>, Option<IpNet>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Connectivity<'run> {
    // --- [CLIENTS]

    pub(crate) fn mounting(&self, filesystem: &Id<{ Kind::SharedFilesystem }>) -> BTreeSet<Id<{ Kind::Machine }>> {
        let placed = self.placement.resources.volumes.iter().filter(|volume| {
            let standing = volumes::standing(&self.state.volumes, volume);
            [volume.shared_filesystem(), standing.shared_filesystem()].contains(&Some(filesystem))
        });
        let placed = placed.flat_map(|volume| volume.on.iter().cloned());
        let is_there = |volume: &&NamedVolume| matches!(&volume.storage, NamedStorage::Shared { filesystem: held, .. } if held == filesystem);
        let former = self.state.volumes.moves.iter().filter(|(_, moving)| moving.former.iter().any(|former| is_there(&former)));
        let former = former.flat_map(|(volume, moving)| moving.former.iter().chain(self.state.volumes.named.get(volume)));
        let held = self.state.volumes.named.values().filter(is_there).chain(former);
        let machines = placed.chain(held.flat_map(|volume| volume.storage.targets())).filter_map(|target| target.try_as_machine_ref().cloned());
        machines.filter(|client| self.environment.machines.iter().any(|machine| machine.id == *client)).collect()
    }

    pub(crate) fn client_addresses(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, client: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let served = self.served_disks().find(|(served, _)| served.id == *filesystem);
        let paths = served.and_then(|(_, disk)| self.paths_to_disk(&disk.on, client).ok());
        let sources = paths.into_iter().flatten().flat_map(|path| match &path.route {
            Route::Loopback => BTreeSet::from([IpAddr::V4(Ipv4Addr::LOCALHOST)]),
            route => route.sources().into_iter().filter(|source| source.prefix_len() == source.max_prefix_len()).map(|source| source.addr()).collect(),
        });
        sources.collect()
    }

    // --- [DISKS]

    pub(crate) fn served_disks(&self) -> impl Iterator<Item = (&'run SharedFilesystem, &'run Disk)> {
        self.environment.shared_filesystems.iter().filter_map(move |filesystem| if let Source::Nfs { disk } = &filesystem.source { Some((filesystem, self.environment.disk(disk)?)) } else { None })
    }

    pub(crate) fn security(&self, server: &Id<{ Kind::Machine }>) -> Security {
        let exported = self.state.records.values().filter(|record| record.outputs_of::<DiskExport>().is_some());
        let mut recorded = exported.filter_map(|record| DiskExport::work(&record.current.as_ref()?.work)).filter(|export| export.on == *server).map(|export| export.security);
        let is_alone = self.hosts.hosts().nth(1).is_none();
        recorded.next().unwrap_or(if is_alone || self.is_meshed(server) { Security::Mesh } else { Security::Mutual })
    }

    pub(crate) fn is_meshed(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.interfaces(machine).iter().any(|interface| interface.network.is_encrypted()) }

    fn disk_server(&self, on: &Id<{ Kind::Machine }>) -> Server<Address, EnvironmentAddress> {
        let interfaces = self.interfaces(on).iter();
        let (transport, interfaces, local) = match self.security(on) {
            Security::Mesh => (Transport::Plain, interfaces.filter(|interface| interface.network.is_encrypted()).collect_vec(), Some(Binding::Loopback)),
            Security::Mutual => (Transport::Tls(self.state.authority().unwrap_or_else(|| paths::Trust::Authority(String::new()))), interfaces.collect(), None),
        };
        let bindings = local.into_iter().chain(interfaces.into_iter().map(|interface| Binding::Address { address: interface.attachment, admits: None }));
        Server { host: Some(on.into()), listeners: bindings.map(|binding| listener(binding, transport.clone(), None)).collect() }
    }

    fn paths_to_disk(&self, on: &Id<{ Kind::Machine }>, client: &Id<{ Kind::Machine }>) -> Result<NEVec<Path<Address>>, PathError> {
        let host = Address::from(client);
        Ok(self.hosts.paths(&Caller { host: &host, namespace: Namespace::Host, project: &self.own }, &self.disk_server(on))?)
    }

    pub(super) fn file_openings(&self, server: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (Vec<NonZero<u16>>, BTreeSet<(Opening, NonZero<u16>)>)> {
        self.served_disks().filter(move |(_, disk)| disk.on == *server).map(move |(filesystem, disk)| {
            let paths = self.mounting(&filesystem.id).into_iter().filter_map(|client| self.paths_to_disk(&disk.on, &client).ok()).flatten().collect_vec();
            (vec![PORT], paths.iter().flat_map(Path::openings).collect())
        })
    }

    pub(crate) fn file_identities(&self) -> BTreeSet<Id<{ Kind::Machine }>> {
        let encrypted = self.served_disks().filter(|(_, disk)| self.security(&disk.on) == Security::Mutual);
        encrypted.flat_map(|(filesystem, disk)| self.mounting(&filesystem.id).into_iter().chain([disk.on.clone()])).collect()
    }

    // --- [PATHS]

    pub(crate) fn mount_path(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, client: &Id<{ Kind::Machine }>) -> Result<MountPath, DeploymentError> {
        let address = Address::from(filesystem);
        let undeclared = || refused(&address, "is not declared");
        match self.environment.filesystem_server(filesystem).ok_or_else(undeclared)? {
            FileServer::Machine(on) => {
                let path = self.paths_to_disk(on, client)?.into_iter().min_by_key(|path| path.route.reach() == Reach::Mesh);
                let host = path.as_ref().and_then(|path| path.endpoints.values().next()?.socket.as_ref()).map(|socket| socket.host.clone());
                path.zip(host).map(|(path, host)| MountPath { path, host, target: None }).ok_or_else(|| refused(&address, format!("waits for an address of {on}, which reported none yet")))
            }
            FileServer::External(ExportLocation { host, .. }) => {
                let server = Server { host: None, listeners: vec![listener(Binding::Internet { admits: None }, Transport::Plain, Some(host.clone()))] };
                let caller = Address::from(client);
                let paths = self.hosts.paths(&Caller { host: &caller, namespace: Namespace::Host, project: &self.own }, &server).map_err(PathError::from)?;
                Ok(MountPath { path: first(paths), host: host.clone(), target: None })
            }
            FileServer::Supplier(_) => {
                let machine = self.environment.machines.iter().find(|machine| machine.id == *client).ok_or_else(|| refused(&client.into(), "is not declared"))?;
                let targets = self.mount_targets(&address);
                let reached = targets.iter().filter_map(|target| self.path_to_target(&address, target, machine).ok().map(|path| (target, path)));
                let zone = machine.capacity.provider_scope().and_then(|scope| scope.location.zone());
                let nearest = reached.min_by_key(|(target, path)| (target.export.locality.zone.as_deref() != zone, path.route.reach()));
                let unreached = || refused(&address.child(Segment::Machine(client.name().clone())), format!("no private network connects it with a recorded address of {address}"));
                nearest.map(|(target, path)| MountPath { path, host: target.export.host.clone(), target: target.address.clone() }).ok_or_else(unreached)
            }
        }
    }

    // --- [SUPPLIERS]

    fn mount_targets(&self, filesystem: &Address) -> Vec<Target<'run>> {
        let state = self.state;
        let joined = state.work(filesystem).and_then(HostedFilesystem::work).and_then(|work| match &work.service {
            Service::Filestore { network: Some(NetworkReference::Declared(network)), .. } => Some((network, None)),
            Service::Filestore { .. } | Service::AzureFiles { .. } | Service::Efs { .. } => None,
        });
        let own = state.outputs::<HostedFilesystem>(filesystem).into_iter().flat_map(|hosted| &hosted.details.exports);
        let own = own.map(|export| Target { address: None, export, subnet: joined });
        let recorded = state.records.keys().filter(|address| matches!(address.segments(), [_, Segment::Subnet(_)]) && filesystem.contains(address));
        let recorded = recorded.filter_map(|address| {
            let subnet = match &state.work(address).and_then(MountTarget::work)?.subnet {
                SubnetReference::Declared { network, cidr } => Some((network, Some(*cidr))),
                SubnetReference::Existing(_) => None,
            };
            Some(Target { address: Some(address.clone()), export: &state.outputs::<MountTarget>(address)?.details.export, subnet })
        });
        own.chain(recorded).collect()
    }

    fn path_to_target(&self, filesystem: &Address, Target { address, export, subnet }: &Target<'_>, client: &Machine) -> Result<Path<Address>, DeploymentError> {
        let (id, caller) = (address.clone().unwrap_or_else(|| filesystem.clone()), Address::from(&client.id));
        let ip = match &export.host {
            Host::Ipv4(address) => IpAddr::V4(*address),
            Host::Ipv6(address) => IpAddr::V6(*address),
            Host::Domain(name) => return Err(refused(&id, format!("its supplier names it `{name}` and no address"))),
        };
        let transport = if matches!(export.transport, zirbana_volumes::Transport::Plain { .. }) { Transport::Plain } else { Transport::Tls(paths::Trust::Public) };
        let near = self.hosts.host(&caller).cloned();
        let (hosts, interface) = match subnet {
            Some((network, range)) => {
                let (declared, subnet) = self.declared_subnet(network, *range).ok_or_else(|| refused(&id, format!("stands in {network}, which is not declared")))?;
                let network =
                    self.hosts.hosts().flat_map(|host| &host.interfaces).map(|interface| &interface.network).find(|joined| !joined.is_encrypted() && joined.name == declared.id.name().as_ref());
                let network = network.cloned().ok_or_else(|| refused(&id, format!("no machine has an address in {} yet", declared.id)))?;
                let range = range.unwrap_or_else(|| ip.into());
                let routes = subnet.map_or_default(|subnet| routes(declared, subnet));
                (self.hosts.hosts().cloned().collect_vec(), Interface { device: None, network, attachment: Attachment { range, address: Some(ip) }, masquerade: None, routes, forwards: false })
            }
            None => {
                let supplied = export.locality.network.as_deref().map(|network| NetworkIdentity::cloud(id.root().to_string(), network));
                let network = Network { name: id.to_string(), declared_by: String::new(), identity: supplied, prefixes: BTreeSet::new(), peers: BTreeMap::new() };
                let interface = |ip: IpAddr| Interface {
                    device: None,
                    network: network.clone(),
                    attachment: Attachment { range: ip.into(), address: Some(ip) },
                    masquerade: None,
                    routes: BTreeMap::new(),
                    forwards: false,
                };
                let joined = near.into_iter().map(|host| {
                    let addresses = host.addresses.iter().copied().filter(|address| networks::is_private(*address) && address.is_ipv4() == ip.is_ipv4());
                    networks::Host { interfaces: addresses.map(interface).collect(), ..host.clone() }
                });
                (joined.collect(), interface(ip))
            }
        };
        let (attachment, target) = (interface.attachment, networks::Host { id: id.clone(), addresses: [ip].into(), egress: None, interfaces: vec![interface] });
        let server = Server { host: Some(id), listeners: vec![listener(Binding::Address { address: attachment, admits: None }, transport, None)] };
        let paths = Topology::new(hosts.into_iter().chain([target])).paths(&Caller { host: &caller, namespace: Namespace::Host, project: &self.own }, &server).map_err(PathError::from)?;
        Ok(first(paths))
    }

    fn declared_subnet(&self, network: &Id<{ Kind::Network }>, range: Option<IpNet>) -> Option<(&'run Vpc, Option<&'run Subnet>)> {
        let declared = self.environment.networks.iter().find(|declared| declared.id == *network)?;
        Some((declared, declared.subnets.iter().find(|subnet| Some(subnet.cidr) == range)))
    }
}

fn listener<P: Ord>(binding: Binding<P>, transport: Transport, hostname: Option<Host>) -> Listener<P> {
    Listener { binding, audience: Audience::Callers, ports: NEBTreeMap::new("nfs".to_owned(), paths::Port { transport, hostname, number: Some(PORT) }) }
}

fn first<H>(paths: NEVec<Path<H>>) -> Path<H> { paths.into_nonempty_iter().next().0 }
