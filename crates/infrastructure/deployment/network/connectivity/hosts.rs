use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::cluster::{Cluster, Distribution, Kubernetes};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::network::{Mesh, Nat, Provider, Subnet, Vpc};
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Origin, Segment};
use zirbana_accounts::{Identity, ObjectReference, Observation};
use zirbana_certificates::SubjectName;
use zirbana_reachability::networks::{Attachment, Host, Interface, Network, NetworkIdentity, NextHop, Peer, is_private};
use zirbana_virtual_networks::resources::{NatGateway, Resource};
use zirbana_virtual_networks::topology::{Part, ResourceKey};

use crate::machines::hosts::Facts;
use crate::network::meshes::DeclaredMesh;
use crate::plan::inventory::Inventory;
use crate::state::Snapshot;
use crate::state::work::certificates::CertificateRequest;
use crate::state::work::meshes::{JoinedMesh, MembershipRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Reported<'host> {
    pub facts: Option<&'host Facts>,
    pub server: Option<&'host Observation<zirbana_compute::machines::Machine>>,
}

impl Reported<'_> {
    fn addresses(self) -> Option<Vec<(IpAddr, Option<String>)>> {
        let interfaces = self.facts.and_then(|facts| facts.connectivity.0.as_ref().ok());
        let read = interfaces.map(|interfaces| interfaces.iter().flat_map(|interface| interface.routable_addresses().map(|address| (address, Some(interface.name.clone())))).collect());
        read.or_else(|| self.server.map(|server| server.observed.private.iter().map(|address| (*address, None)).collect()).filter(|supplied: &Vec<_>| !supplied.is_empty()))
    }

    pub(crate) fn public(self, machine: &Machine) -> Option<BTreeSet<IpAddr>> {
        let global = |addresses: Vec<IpAddr>| addresses.iter().map(IpAddr::to_canonical).filter(IpAddr::is_global).collect::<BTreeSet<_>>();
        let own = global(self.addresses().into_iter().flatten().map(|(address, _)| address).collect());
        let known = |addresses: BTreeSet<IpAddr>| (!addresses.is_empty()).then_some(addresses);
        let dialed = || {
            let Capacity::Ssh(login) = &machine.capacity else { return None };
            known(global(self.facts.map_or_else(|| login.host.to_string().parse().into_iter().collect(), |facts| facts.dialed.clone())))
        };
        match self.server {
            Some(server) => Some(&own | &global(server.observed.public.clone())),
            None => known(own).or_else(dialed),
        }
    }

    pub(crate) fn is_located(self) -> bool { self.addresses().is_some() }

    pub(crate) fn egress<'gateway>(self, environment: &Environment, machine: &Machine, gateway: impl Fn(&ResourceKey) -> Option<&'gateway Resource>) -> Option<BTreeSet<IpNet>> {
        let public = self.public(machine);
        let translated = gateways(environment, machine, public.as_ref()).map(|(key, nat)| match gateway(&key) {
            Some(Resource::NatGateway(NatGateway { addresses, .. })) if !addresses.is_empty() => addresses.clone(),
            _ => nat.addresses.iter().copied().collect(),
        });
        let translated = translated.reduce(|one, other| if one.is_empty() || other.is_empty() { BTreeSet::new() } else { &one | &other });
        let (own, ipv6): (BTreeSet<_>, BTreeSet<_>) = public.into_iter().flatten().partition(IpAddr::is_ipv4);
        let ipv4 = translated.map_or(own, |addresses| addresses.into_iter().map(IpAddr::from).collect());
        let is_closed = self.is_located() && environment.subnets_for(&machine.id).map(|(network, subnet)| is_closed(network, subnet)).reduce(|one, other| one && other) == Some(true);
        (is_closed || !ipv4.is_empty()).then(|| ipv4.into_iter().chain(ipv6).map(IpNet::from).collect())
    }
}

struct Networking<'run> {
    environment: &'run Environment,
    own: EnvironmentAddress,
    state: Option<&'run Snapshot>,
    identities: BTreeMap<&'run Id<{ Kind::Network }>, NetworkIdentity>,
    gateways: &'run BTreeMap<Name, crate::network::observation::Network>,
    meshes: Meshes<'run>,
}

impl<'run> Networking<'run> {
    fn new(document: &'run Document, environment: &'run Environment, inventory: &'run Inventory, state: Option<&'run Snapshot>, is_current: impl Fn(&Name) -> bool) -> Self {
        let own = EnvironmentAddress { backend: document.backend.clone(), environment: environment.id.clone() };
        let identities = environment.networks.iter().filter_map(|network| {
            let ObjectReference { identity: Identity { immutable, .. }, scope, .. } = state?.object(&(&network.id).into())?;
            Some((&network.id, NetworkIdentity::cloud(scope.as_ref()?.provider.clone(), immutable)))
        });
        let identities = identities.collect();
        Self { environment, own, state, identities, gateways: &inventory.connectivity, meshes: Meshes::new(inventory.mesh.as_ref(), state, is_current) }
    }

    fn host(&self, machine: &Machine, reported: Reported<'_>, is_ordered: bool) -> Host<Address> {
        let (id, addresses) = (&machine.id, reported.addresses().or_else(|| self.certified(&machine.id)));
        let is_next_hop = self.environment.networks.iter().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).any(|route| route.via == *id);
        let forwards = is_next_hop && self.state.is_none_or(|state| state.availability(machine).retains_work());
        let attached = self.environment.subnets_for(id).flat_map(|(network, subnet)| {
            let read = addresses.iter().flatten().filter(|(address, _)| subnet.cidr.contains(address) && is_private(*address)).map(|(address, device)| (Some(*address), device.clone()));
            let attached = read.chain((addresses.is_none() && is_ordered).then_some((None, None))).collect_vec();
            let (network, routes) = (self.network(network), routes(network, subnet));
            attached.into_iter().map(move |(address, device)| Interface {
                device,
                network: network.clone(),
                attachment: Attachment { range: subnet.cidr, address },
                masquerade: None,
                routes: routes.clone(),
                forwards,
            })
        });
        let interfaces = attached.chain(self.meshed(id)).collect_vec();
        let own = interfaces.iter().filter_map(|interface| interface.attachment.address);
        let addresses = addresses.iter().flatten().map(|(address, _)| *address).chain(own).collect();
        let gateway = |key: &ResourceKey| Some(&self.gateways.get(key.network.as_str())?.observed.get(key)?.observed);
        Host { id: id.into(), addresses, egress: reported.egress(self.environment, machine, gateway), interfaces }
    }

    fn certified(&self, machine: &Id<{ Kind::Machine }>) -> Option<Vec<(IpAddr, Option<String>)>> {
        let state = self.state.filter(|state| state.is_down(machine.name()))?;
        let is_here = |address: &&Address| match address.segments() {
            [Segment::Machine(on), Segment::Certificate] | [Segment::Instance(_), Segment::Machine(on), Segment::Certificate] => on == machine.name(),
            [Segment::Instance(instance), Segment::Certificate] => state.writer(instance).is_ok_and(|server| server.machine == Some(machine)),
            _ => false,
        };
        let issued = state.records.keys().filter(is_here).filter_map(|address| state.outputs::<CertificateRequest>(address));
        let addresses = issued.flat_map(|issued| issued.names.iter()).filter_map(|name| if let SubjectName::Ip(address) = name { Some(*address) } else { None });
        let addresses = addresses.unique().map(|address| (address, None)).collect_vec();
        (!addresses.is_empty()).then_some(addresses)
    }

    fn meshed(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = Interface<Address>> {
        let interface = |mesh: &Mesh, device: Option<&String>, prefixes: &BTreeSet<IpNet>, attachment: Attachment| {
            let network = Network {
                name: mesh.to_string(),
                declared_by: self.own.to_string(),
                identity: Some(NetworkIdentity::Mesh(mesh.identity(&self.own))),
                prefixes: prefixes.clone(),
                peers: BTreeMap::new(),
            };
            Interface { device: device.cloned(), network, attachment, masquerade: None, routes: BTreeMap::new(), forwards: false }
        };
        let joined = self.meshes.joined(machine).flat_map(move |(request, JoinedMesh { membership, .. }, addresses)| {
            let attached = addresses.into_iter().map(|address| {
                let range = membership.ranges.iter().find(|range| range.contains(&address)).copied();
                interface(&request.mesh(), Some(&membership.interface), &membership.ranges, Attachment { range: range.unwrap_or_else(|| address.into()), address: Some(address) })
            });
            attached.collect_vec()
        });
        let joining = self.meshes.joining(machine).map(|(mesh, range)| interface(mesh, None, &BTreeSet::from([range]), Attachment { range, address: None }));
        joined.chain(joining)
    }

    fn cluster(&self, id: &Id<{ Kind::Cluster }>, Kubernetes { egress, .. }: &Kubernetes) -> Host<Address> {
        let within =
            self.environment.networks.iter().flat_map(|network| egress.iter().filter(move |range| network.prefixes().any(|prefix| prefix.contains(*range))).map(move |range| (network, *range)));
        let interfaces = within.map(|(network, range)| Interface {
            device: None,
            network: self.network(network),
            attachment: Attachment { range, address: None },
            masquerade: None,
            routes: BTreeMap::new(),
            forwards: false,
        });
        let interfaces = interfaces.collect();
        Host { id: id.into(), addresses: BTreeSet::new(), egress: (!egress.is_empty()).then(|| egress.iter().copied().collect()), interfaces }
    }

    fn network(&self, network: &Vpc) -> Network {
        let peers = self.environment.networks.iter().filter(|other| network.is_peered_with(other));
        let peers = peers.map(|peer| (peer.id.name().to_string(), Peer { identity: self.identities.get(&peer.id).cloned(), prefixes: peer.prefixes().collect() }));
        Network {
            name: network.id.name().to_string(),
            declared_by: self.own.to_string(),
            identity: self.identities.get(&network.id).cloned(),
            prefixes: network.prefixes().collect(),
            peers: peers.collect(),
        }
    }
}

#[derive(Default)]
struct Meshes<'run> {
    declared: Option<&'run DeclaredMesh>,
    joined: BTreeMap<&'run Name, Vec<(Uuid, &'run MembershipRequest, &'run JoinedMesh)>>,
    joining: BTreeSet<&'run Id<{ Kind::Machine }>>,
    is_moved: bool,
}

impl<'run> Meshes<'run> {
    fn new(declared: Option<&'run DeclaredMesh>, state: Option<&'run Snapshot>, is_current: impl Fn(&Name) -> bool) -> Self {
        let Some(state) = state else { return Self::default() };
        let joining = declared.map_or_default(|mesh| mesh.joining.iter().filter(|machine| !mesh.is_served(machine, state) && !is_current(machine.name())).collect::<BTreeSet<_>>());
        let is_moved = declared.is_none_or(|mesh| mesh.requests.keys().all(|machine| joining.contains(machine) || mesh.is_served(machine, state)));
        let joined = state.joined_meshes().sorted_by_key(|(_, mesh, ..)| declared.is_none_or(|declared| declared.id != *mesh));
        let joined = joined.map(|(machine, mesh, request, joined)| (machine, [(mesh, request, joined)]));
        Self { declared, joined: grouped(joined), joining, is_moved }
    }

    fn joined(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'run MembershipRequest, &'run JoinedMesh, BTreeSet<IpAddr>)> {
        let joined = self.joined.get(machine.name()).into_iter().flatten().copied();
        joined.map(move |(mesh, request, joined)| {
            let requested = self.declared.filter(|declared| declared.id == mesh).and_then(|declared| declared.requests.get(machine));
            let addresses = match (self.is_moved, requested) {
                (true, requested) => requested.map_or_default(|requested| requested.addresses(&joined.membership)),
                (false, _) => joined.membership.addresses.iter().copied().collect(),
            };
            (request, joined, addresses)
        })
    }

    fn joining(&self, machine: &Id<{ Kind::Machine }>) -> Option<(&'run Mesh, IpNet)> { self.declared.filter(|_| self.joining.contains(machine)).map(|declared| (&declared.mesh, declared.range())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reported<'facts>(
    (document, environment): (&Document, &Environment),
    (inventory, state): (&'facts Inventory, Option<&Snapshot>),
    current: impl Fn(&Name) -> Option<&'facts Facts>,
) -> BTreeMap<ComputeTarget, Host<Address>> {
    let networking = Networking::new(document, environment, inventory, state, |machine| current(machine).is_some());
    let machines = environment.machines.iter().map(|machine| {
        let (name, seen) = (machine.id.name(), inventory.machines.get(machine.id.name()));
        let reported = Reported { facts: current(name).or_else(|| seen?.host.as_ref()), server: seen.and_then(|seen| seen.server.as_ref()) };
        (machine.id.clone().into(), networking.host(machine, reported, seen.is_some_and(crate::plan::inventory::Machine::starts)))
    });
    let clusters = environment.clusters.iter().filter_map(|Cluster { id, distribution, .. }| match distribution {
        Distribution::Kubernetes(kubernetes) => Some((id.clone().into(), networking.cluster(id, kubernetes))),
        Distribution::K3s(_) => None,
    });
    machines.chain(clusters).collect()
}

pub(crate) fn gateways<'env>(environment: &'env Environment, machine: &Machine, public: Option<&BTreeSet<IpAddr>>) -> impl Iterator<Item = (ResourceKey, &'env Nat)> {
    let has_address = public.into_iter().flatten().any(IpAddr::is_ipv4);
    let subnets = environment.subnets_for(&machine.id).filter(move |(network, _)| match network.provider {
        Some(Provider::Aws(_) | Provider::Azure(_)) => true,
        Some(Provider::Digitalocean(_) | Provider::Google(_)) | None => !has_address,
    });
    subnets.filter_map(|(network, subnet)| Some((ResourceKey { network: network.id.name().to_string(), part: Part::NatGateway(subnet.cidr) }, subnet.nat.as_ref()?)))
}

fn is_closed(network: &Vpc, subnet: &Subnet) -> bool {
    let is_ours = [&network.origin, &subnet.origin].into_iter().all(|origin| *origin == Origin::Create);
    let has_exit = subnet.nat.is_some() || subnet.routes.iter().any(|route| route.to.prefix_len() == 0);
    match network.provider {
        Some(Provider::Aws(_) | Provider::Digitalocean(_) | Provider::Google(_)) => is_ours && !has_exit,
        Some(Provider::Azure(_)) | None => false,
    }
}

pub(super) fn routes(network: &Vpc, subnet: &Subnet) -> BTreeMap<IpNet, NextHop<Address>> {
    match network.provider {
        Some(Provider::Google(_)) => BTreeMap::new(),
        Some(Provider::Aws(_) | Provider::Azure(_) | Provider::Digitalocean(_)) | None => subnet.routes.iter().map(|route| (route.to, NextHop::Host((&route.via).into()))).collect(),
    }
}
