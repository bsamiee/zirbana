use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use zirbana::cluster::{Cluster, Distribution, Kubernetes};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::network::{Mesh, Nat, Provider, Subnet, Vpc};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Origin};
use zirbana_accounts::{Identity, ObjectReference, Observation};
use zirbana_certificates::SubjectName;
use zirbana_reachability::networks::{Attachment, Host, Interface, Network, NetworkIdentity, Peer, is_private};
use zirbana_virtual_networks::resources::{NatGateway, Resource};
use zirbana_virtual_networks::topology::{Part, ResourceKey};

use crate::machines::hosts::Facts;
use crate::network::meshes::DeclaredMesh;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::certificates::CertificateRequest;
use crate::state::work::meshes::JoinedMesh;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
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
}

pub(crate) struct Reports<'run> {
    pub machines: BTreeMap<&'run Name, Reported<'run>>,
    pub starting: BTreeSet<&'run Name>,
    pub networks: &'run BTreeMap<Name, crate::network::observation::Network>,
    pub mesh: Option<&'run DeclaredMesh>,
    pub refreshed: BTreeSet<&'run Name> = BTreeSet::new(),
}

impl<'run> Reports<'run> {
    pub(crate) fn refreshed(mut self, facts: impl IntoIterator<Item = (&'run Name, &'run Facts)>) -> Self {
        for (machine, facts) in facts {
            self.machines.entry(machine).or_default().facts = Some(facts);
            self.refreshed.insert(machine);
        }
        self
    }
}

struct Networking<'run> {
    operator: &'run Operator<'run>,
    reports: Reports<'run>,
    state: &'run Snapshot,
    own: EnvironmentAddress,
    joining: BTreeSet<&'run Id<{ Kind::Machine }>>,
    is_moved: bool,
}

impl<'run> Networking<'run> {
    fn new(operator: &'run Operator<'run>, reports: Reports<'run>, state: &'run Snapshot) -> Self {
        let joining = reports.mesh.map_or_default(|mesh| mesh.joining.iter().filter(|machine| !mesh.is_served(machine, state) && !reports.refreshed.contains(machine.name())).collect::<BTreeSet<_>>());
        let is_moved = reports.mesh.is_none_or(|mesh| mesh.members.iter().all(|machine| joining.contains(machine) || mesh.is_served(machine, state)));
        Self { operator, reports, state, own: operator.own_address(), joining, is_moved }
    }

    // --- [HOSTS]

    fn machine(&self, machine: &Machine) -> Host<Address> {
        let (id, name, Reports { machines, starting, networks, .. }) = (&machine.id, machine.id.name(), &self.reports);
        let reported = machines.get(name).copied().unwrap_or_default();
        let addresses = reported.addresses().or_else(|| self.certified(id));
        let is_next_hop = self.operator.environment.networks.iter().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).any(|route| route.via == *id);
        let forwards = is_next_hop && self.state.availability(machine).retains_work();
        let attached = self.operator.environment.subnets_for(id).flat_map(|(network, subnet)| {
            let read = addresses.iter().flatten().filter(|(address, _)| subnet.cidr.contains(address) && is_private(*address)).map(|(address, device)| (Some(*address), device.clone()));
            let attached = read.chain((addresses.is_none() && starting.contains(name)).then_some((None, None))).collect_vec();
            let (network, routes) = (self.network(network), routes(network, subnet));
            attached.into_iter().map(move |(address, device)| {
                let attachment = Attachment { range: subnet.cidr, address };
                Interface { device, routes: routes.clone(), forwards, ..Interface::<Address>::new(network.clone(), attachment) }
            })
        });
        let interfaces = attached.chain(self.meshed(id)).collect_vec();
        let own = interfaces.iter().filter_map(|interface| interface.attachment.address);
        let addresses = addresses.iter().flatten().map(|(address, _)| *address).chain(own).collect();
        let gateway = |key: &ResourceKey| Some(&networks.get(key.network.as_str())?.observed.get(key)?.observed);
        Host { id: id.into(), addresses, egress: self.operator.egress(machine, reported, gateway), interfaces }
    }

    fn certified(&self, machine: &Id<{ Kind::Machine }>) -> Option<Vec<(IpAddr, Option<String>)>> {
        let state = Some(self.state).filter(|state| state.is_down(machine.name()))?;
        let is_here = |address: &&Address| match StepKind::of(address) {
            Some(StepKind::MachineCertificate(on) | StepKind::MemberCertificate(_, on)) => on == machine.name(),
            Some(StepKind::ServerCertificate(instance)) => state.writer(instance).is_ok_and(|server| server.machine == Some(machine)),
            _ => false,
        };
        let issued = state.records.keys().filter(is_here).filter_map(|address| state.outputs::<CertificateRequest>(address));
        let addresses = issued.flat_map(|issued| issued.names.iter()).filter_map(|name| if let SubjectName::Ip(address) = name { Some(*address) } else { None });
        let addresses = addresses.unique().map(|address| (address, None)).collect_vec();
        (!addresses.is_empty()).then_some(addresses)
    }

    fn cluster(&self, id: &Id<{ Kind::Cluster }>, Kubernetes { egress, .. }: &Kubernetes) -> Host<Address> {
        let within = self.operator.environment.networks.iter().cartesian_product(egress).filter(|(network, range)| network.prefixes().any(|prefix| prefix.contains(*range)));
        let interfaces = within.map(|(network, range)| Interface::new(self.network(network), Attachment { range: *range, address: None }));
        Host { id: id.into(), addresses: BTreeSet::new(), egress: (!egress.is_empty()).then(|| egress.iter().copied().collect()), interfaces: interfaces.collect() }
    }

    // --- [NETWORKS]

    fn meshed(&self, machine: &Id<{ Kind::Machine }>) -> Vec<Interface<Address>> {
        let interface = |mesh: &Mesh, prefixes: BTreeSet<IpNet>, attachment: Attachment| {
            let identity = Some(NetworkIdentity::Mesh(mesh.identity(&self.own)));
            Interface::new(Network { identity, prefixes, ..Network::new(mesh.to_string(), self.own.to_string()) }, attachment)
        };
        let declared = self.reports.mesh;
        let joined = self.state.joined_meshes().filter(|(member, ..)| *member == machine.name());
        let joined = joined.sorted_by_key(|(_, mesh, ..)| declared.is_none_or(|declared| declared.id != *mesh)).flat_map(|(_, mesh, request, JoinedMesh { membership, .. })| {
            let requested = declared.filter(|declared| declared.id == mesh).and_then(|declared| declared.request(machine));
            let is_used = |address: &IpAddr| !self.is_moved || requested.as_ref().is_some_and(|requested| requested.addresses(membership).contains(address));
            let attached = membership.addresses.iter().copied().filter(is_used).map(|address| {
                let range = membership.ranges.iter().find(|range| range.contains(&address)).copied();
                let attachment = Attachment { range: range.unwrap_or_else(|| address.into()), address: Some(address) };
                Interface { device: Some(membership.interface.clone()), ..interface(&request.mesh(), membership.ranges.clone(), attachment) }
            });
            attached.collect_vec()
        });
        let joining = declared.filter(|_| self.joining.contains(machine)).map(|declared| interface(&declared.mesh, [declared.range()].into(), Attachment { range: declared.range(), address: None }));
        joined.chain(joining).collect()
    }

    fn network(&self, network: &Vpc) -> Network {
        let peers = self.operator.environment.networks.iter().filter(|other| network.is_peered_with(other));
        let peers = peers.map(|peer| (peer.id.name().to_string(), Peer { identity: self.identity(peer), prefixes: peer.prefixes().collect() }));
        Network { identity: self.identity(network), prefixes: network.prefixes().collect(), peers: peers.collect(), ..Network::new(network.id.name().to_string(), self.own.to_string()) }
    }

    fn identity(&self, network: &Vpc) -> Option<NetworkIdentity> {
        let ObjectReference { identity: Identity { immutable, .. }, scope, .. } = self.state.object(&(&network.id).into())?;
        Some(NetworkIdentity::cloud(scope.as_ref()?.provider.clone(), immutable))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn reported_hosts(&self, reports: Reports<'_>, state: Option<&Snapshot>) -> BTreeMap<ComputeTarget, Host<Address>> {
        let unrecorded = Snapshot::default();
        let networking = Networking::new(self, reports, state.unwrap_or(&unrecorded));
        let machines = self.environment.machines.iter().map(|machine| (machine.id.clone().into(), networking.machine(machine)));
        let clusters = self.environment.clusters.iter().filter_map(|Cluster { id, distribution, .. }| match distribution {
            Distribution::Kubernetes(kubernetes) => Some((id.clone().into(), networking.cluster(id, kubernetes))),
            Distribution::K3s(_) => None,
        });
        machines.chain(clusters).collect()
    }

    // --- [EGRESS]

    pub(crate) fn egress<'gateway>(&self, machine: &Machine, reported: Reported<'_>, gateway: impl Fn(&ResourceKey) -> Option<&'gateway Resource>) -> Option<BTreeSet<IpNet>> {
        let public = reported.public(machine);
        let translated = self.nat_gateways(machine, public.as_ref()).map(|(key, nat)| match gateway(&key) {
            Some(Resource::NatGateway(NatGateway { addresses, .. })) if !addresses.is_empty() => addresses.clone(),
            _ => nat.addresses.iter().copied().collect(),
        });
        let translated = translated.reduce(|one, other| if one.is_empty() || other.is_empty() { BTreeSet::new() } else { &one | &other });
        let (own, ipv6): (BTreeSet<_>, BTreeSet<_>) = public.into_iter().flatten().partition(IpAddr::is_ipv4);
        let ipv4 = translated.map_or(own, |addresses| addresses.into_iter().map(IpAddr::from).collect());
        let is_closed = reported.is_located() && self.environment.subnets_for(&machine.id).map(|(network, subnet)| is_closed(network, subnet)).reduce(|one, other| one && other) == Some(true);
        (is_closed || !ipv4.is_empty()).then(|| ipv4.into_iter().chain(ipv6).map(IpNet::from).collect())
    }

    pub(crate) fn nat_gateways(&self, machine: &Machine, public: Option<&BTreeSet<IpAddr>>) -> impl Iterator<Item = (ResourceKey, &Nat)> {
        let has_address = public.into_iter().flatten().any(IpAddr::is_ipv4);
        let subnets = self.environment.subnets_for(&machine.id).filter(move |(network, _)| match network.provider {
            Some(Provider::Aws(_) | Provider::Azure(_)) => true,
            Some(Provider::Digitalocean(_) | Provider::Google(_)) | None => !has_address,
        });
        subnets.filter_map(|(network, subnet)| Some((ResourceKey { network: network.id.name().to_string(), part: Part::NatGateway(subnet.cidr) }, subnet.nat.as_ref()?)))
    }
}

fn is_closed(network: &Vpc, subnet: &Subnet) -> bool {
    let is_ours = [&network.origin, &subnet.origin].into_iter().all(|origin| *origin == Origin::Create);
    let has_exit = subnet.nat.is_some() || subnet.routes.iter().any(|route| route.to.prefix_len() == 0);
    match network.provider {
        Some(Provider::Aws(_) | Provider::Digitalocean(_) | Provider::Google(_)) => is_ours && !has_exit,
        Some(Provider::Azure(_)) | None => false,
    }
}

pub(super) fn routes(network: &Vpc, subnet: &Subnet) -> BTreeMap<IpNet, Address> {
    match network.provider {
        Some(Provider::Google(_)) => BTreeMap::new(),
        Some(Provider::Aws(_) | Provider::Azure(_) | Provider::Digitalocean(_)) | None => subnet.routes.iter().map(|route| (route.to, (&route.via).into())).collect(),
    }
}
