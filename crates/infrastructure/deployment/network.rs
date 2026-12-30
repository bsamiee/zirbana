use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::machine::{MachineReference, Retirement};
use zirbana::network::{INTERNET, Mesh, Subnet, Vpc, Wireguard};
use zirbana::project::Document;
use zirbana::reference::{Address, Adoption, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana::{environment::Environment, errors::grouped, names::Name};
use zirbana_accounts::{ObjectReference, Scope, is_same};
use zirbana_compute::machines::{AddressScope, NetworkAttachment};
use zirbana_docker::Project;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_machine::{MachineError, docker};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_virtual_networks::group::{Group, Provenance, Settlement};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, Ipv6Access, Machine, Occupant, Protocol};
use zirbana_virtual_networks::topology::{self, Goal, NatSpec, NetworkSpec, Part, ResourceKey, Source, SubnetSpec};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::provider;
use crate::accounts::providers::{Place, network_capabilities};
use crate::changes::machine_address;
use crate::errors::{refused, unsupported_by};
use crate::host::ownership;
use crate::machines::connections::Connections;
use crate::retirement::selection::consumer;
use crate::state::Identities;
use crate::state::Snapshot;
use crate::state::work::networks::{NetworkDetails, NetworkPart};
use crate::state::work::{Infrastructure, Resource, Settled, Supplied};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod certificates;
pub(crate) mod connectivity;
pub(crate) mod ingress;
pub(crate) mod meshes;
pub(crate) mod observation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

#[derive(Clone, Copy)]
struct Declarations<'deployment> {
    document: &'deployment Document,
    environment: &'deployment Environment,
    ingress: Option<&'deployment Ingress>,
}

impl<'deployment> Declarations<'deployment> {
    fn provided(&self) -> impl Iterator<Item = &'deployment Vpc> + Clone + use<'deployment> { self.environment.networks.iter().filter(|network| network.provider.is_some()) }

    fn project(&self) -> Project { ownership::project(&self.document.backend, self.environment.id.name()) }

    fn owner(&self, network: &Name) -> Uuid { Uuid::new_v5(&ownership::owner(&self.project()), network.as_ref().as_bytes()) }

    fn operators(&self, network: &Vpc) -> BTreeSet<IngressRule> {
        let ports = self.environment.public_ssh(network).map(|(_, port)| Protocol::Tcp(port.get().into())).unique();
        admitted(ports, self.environment.operator_ranges(Some(network)).iter().map(IpNet::trunc))
    }

    fn public(&self, network: &Vpc) -> BTreeSet<IngressRule> { admitted(self.environment.ingress_ports(network, self.ingress).map(|port| Protocol::Tcp(port.into())), INTERNET) }

    fn mesh(&self, network: &Vpc) -> BTreeSet<IngressRule> {
        let port = self.document.mesh(self.environment).and_then(|mesh| if let Mesh::Wireguard(Wireguard { port, .. }) = mesh { Some(Protocol::Udp(port.get().into())) } else { None });
        let beside = self.environment.networks.iter().filter(|other| other.id == network.id || network.is_peered_with(other));
        let beside = beside.flat_map(|network| self.environment.members(network)).map(|machine| &machine.id).collect::<BTreeSet<_>>();
        let is_guarded = self.environment.members(network).any(|machine| machine.capacity.security_groups().is_empty());
        let is_dialed = is_guarded && self.environment.hosts().any(|machine| !beside.contains(&machine.id));
        admitted(port.filter(|_| is_dialed), INTERNET)
    }

    fn ingress(&self, network: &Vpc) -> Option<BTreeSet<IngressRule>> {
        (network.origin == Origin::Create).then(|| [self.operators(network), self.public(network), self.mesh(network)].into_iter().flatten().collect())
    }
}

pub(crate) struct Declared<'deployment> {
    pub origin: Option<&'deployment Origin>,
    pub work: NetworkPart,
}

// --- [TOPOLOGY]

pub(crate) struct Topology<'deployment> {
    declarations: Declarations<'deployment>,
    accounts: &'deployment Accounts,
    outline: topology::Topology<()>,
    memberships: BTreeMap<&'deployment Name, BTreeSet<(&'deployment Name, IpNet)>>,
    next_hops: BTreeMap<&'deployment Name, BTreeSet<(&'deployment Name, IpNet, IpNet)>>,
    pub parts: BTreeMap<Address, Declared<'deployment>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl crate::operator::Operator<'_> {
    pub(crate) fn topology<'opened>(&'opened self, environment: &'opened Environment, ingress: Option<&'opened Ingress>) -> Topology<'opened> {
        Topology::new(self.document, environment, &self.accounts, ingress)
    }
}

impl<'deployment> Topology<'deployment> {
    // --- [DECLARATIONS]

    pub(crate) fn new(document: &'deployment Document, environment: &'deployment Environment, accounts: &'deployment Accounts, ingress: Option<&'deployment Ingress>) -> Self {
        let declarations = Declarations { document, environment, ingress };
        let provided = declarations.provided();
        let specifications = provided.clone().filter_map(|network| {
            let spec = declared(network, (declarations.owner(network.id.name()), declarations.ingress(network)));
            Some((network.id.name().to_string(), network_capabilities(network.provider.as_ref()?), spec))
        });
        let subnets = provided.flat_map(|network| network.subnets.iter().map(move |subnet| (network.id.name(), subnet)));
        let memberships = subnets.clone().flat_map(|(network, subnet)| subnet.members().map(move |machine| (machine.name(), [(network, subnet.cidr)])));
        let next_hops = subnets.flat_map(|(network, subnet)| subnet.routes.iter().map(move |route| (route.via.name(), [(network, subnet.cidr, route.to)])));
        let outline = topology::Topology::outline(specifications);
        let topology = Self { declarations, accounts, outline, memberships: grouped(memberships), next_hops: grouped(next_hops), parts: BTreeMap::new() };
        let parts = topology.addresses().filter_map(|(address, provider, origin)| {
            let spec = topology.keys(&address).iter().find_map(|key| topology.outline.part(key))?;
            Some((address, Declared { origin, work: NetworkPart { spec, provider: provider.cloned(), origin: origin.cloned() } }))
        });
        Self { parts: parts.collect(), ..topology }
    }

    fn addresses(&self) -> impl Iterator<Item = (Address, Option<&'deployment zirbana::network::Provider>, Option<&'deployment Origin>)> {
        let networks = self.provided().flat_map(|network| {
            let whole = Address::from(&network.id);
            let subnets = network.subnets.iter().flat_map(|subnet| {
                let address = whole.child(Segment::Subnet(subnet.cidr));
                let gateway = subnet.nat.as_ref().map(|nat| (address.child(Segment::Gateway), None, Some(&nat.origin)));
                [(address.child(Segment::RouteTable), None, None), (address, None, Some(&subnet.origin))].into_iter().chain(gateway)
            });
            let parts = subnets.chain([(whole.child(Segment::Ingress), None, None)]).collect_vec();
            parts.into_iter().chain([(whole, network.provider.as_ref(), Some(&network.origin))])
        });
        let peerings = self.provided().array_combinations().filter(|[local, peer]| local.is_peered_with(peer)).map(|[local, peer]| Address::peering(local.id.name(), peer.id.name()));
        let forwarding = self.next_hops.keys().map(|gateway| machine_address(gateway, Some(Segment::Forwarding)));
        networks.chain(peerings.chain(forwarding).map(|address| (address, None, None)))
    }

    pub(crate) fn owners(&self) -> impl Iterator<Item = Uuid> { self.provided().map(|network| self.declarations.owner(network.id.name())) }

    pub(crate) fn provided(&self) -> impl Iterator<Item = &'deployment Vpc> + Clone + use<'deployment> { self.declarations.provided() }

    pub(crate) fn is_member(&self, network: &Name, prefix: &IpNet, machine: &Name) -> bool { self.memberships.get(machine).is_some_and(|subnets| subnets.contains(&(network, *prefix))) }

    pub(crate) fn joins(&self, network: &Name, machine: &Name) -> bool { self.memberships.get(machine).into_iter().flatten().any(|(joined, _)| *joined == network) }

    pub(crate) fn forwards(&self, machine: &Name) -> bool { self.next_hops.contains_key(machine) }

    pub(crate) fn uplink(&self, network: &Name, prefix: &IpNet) -> Option<IpNet> { self.outline.spec(network.as_ref())?.subnets.get(prefix)?.nat.as_ref()?.uplink }

    pub(crate) fn routes_through(&self, network: &Name, prefix: &IpNet, machine: &Name) -> bool {
        self.next_hops.get(machine).into_iter().flatten().any(|(routed, subnet, _)| (*routed, subnet) == (network, prefix))
    }

    pub(crate) fn unattachable(&self) -> impl Iterator<Item = (Address, DeploymentError)> {
        self.memberships.iter().filter(|(_, subnets)| subnets.len() > 1).map(|(member, subnets)| {
            let reason = format!("subnets of {} require multiple network interfaces", subnets.iter().map(|(network, _)| network).format(" and "));
            (machine_address(member, None), unsupported_by(member, reason))
        })
    }

    pub(crate) fn keys(&self, address: &Address) -> Vec<ResourceKey> {
        let key = |network: &Name, part| ResourceKey { part, network: network.to_string() };
        match address.segments() {
            [Segment::Network(network)] => vec![key(network, Part::Network)],
            [Segment::Network(network), Segment::Ingress] => vec![key(network, Part::Firewall)],
            [Segment::Network(network), Segment::Ingress, Segment::Release] => vec![key(network, Part::Ingress)],
            [Segment::Network(network), Segment::Subnet(cidr)] => vec![key(network, Part::Subnet(*cidr))],
            [Segment::Network(network), Segment::Subnet(cidr), Segment::Gateway] => vec![key(network, Part::NatGateway(*cidr))],
            [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable] => vec![key(network, Part::RouteTable(*cidr))],
            [Segment::Network(network), Segment::Peering(peer)] => vec![key(peer, Part::Peering(network.to_string())), key(network, Part::Peering(peer.to_string()))],
            [Segment::Machine(host), Segment::Forwarding] => self.memberships.get(host).into_iter().flatten().map(|(network, _)| key(network, Part::IpForwarding(host.to_string()))).collect(),
            _ => Vec::new(),
        }
    }

    // --- [ACCOUNTS]

    async fn client(&self, network: &Vpc, state: &Snapshot) -> Result<Arc<dyn Networks>, DeploymentError> {
        let provider = network.provider.as_ref().ok_or_else(|| unsupported_by(network.id.name(), "subnet-scoped routes need a provider"))?;
        let networks = self.accounts.networks(provider, network.id.name()).await?;
        if let Some(Supplied { object, .. }) = state.outputs::<NetworkPart>(&(&network.id).into()) {
            networks.verify_scope(&object.identity.id, object.account.as_deref(), object.scope.as_ref()).await?;
        }
        Ok(networks)
    }

    pub(crate) async fn open(&self, identities: Identities<'_>) -> Result<topology::Topology, DeploymentError> {
        let opened = join_all(self.provided().map(async |network| Ok::<_, DeploymentError>((network, self.client(network, identities.state).await?)))).await;
        self.native(&opened.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?, identities)
    }

    fn native(&self, opened: &[(&Vpc, Arc<dyn Networks>)], identities: Identities<'_>) -> Result<topology::Topology, DeploymentError> {
        let state = identities.state;
        let withdrawn = |address: &Address, _: &Subnet| {
            let table = address.child(Segment::RouteTable);
            let recorded = state.record(&table).into_iter().flat_map(Record::requests).flat_map(destinations).collect::<BTreeSet<_>>();
            &recorded - &self.parts.get(&table).map_or_default(|declared| declared.work.destinations().collect::<BTreeSet<_>>())
        };
        let networks = opened.iter().map(|(network, client)| {
            let spec = specification(network, (self.declarations.owner(network.id.name()), self.declarations.ingress(network)), |address, declared| state.origin(address, declared), withdrawn);
            let peers = spec.peers.into_iter().filter(|peer| opened.iter().any(|(other, _)| other.id.name().as_ref() == peer)).collect();
            (network.id.name().to_string(), Arc::clone(client), NetworkSpec { peers, ..spec })
        });
        let machines = self.declarations.environment.machines.iter().filter_map(|host| {
            let ObjectReference { identity, owner, .. } = identities.object(&(&host.id).into())?;
            let zone = host.capacity.provider_scope().and_then(|scope| scope.location.zone()).map(str::to_owned);
            Some((host.id.name().to_string(), Machine { identity: identity.clone(), owner: *owner, zone }))
        });
        Ok(topology::Topology::new(networks, machines.collect())?)
    }

    pub(crate) fn group<'topology>(&self, native: &'topology topology::Topology, address: &Address, goal: Goal) -> Result<Option<Group<'topology>>, DeploymentError> {
        let declared = native.keys();
        let is_held = |key: &ResourceKey| native.supplier(&key.network).is_some() && (matches!(key.part, Part::Peering(_) | Part::IpForwarding(_)) || declared.contains(key));
        match Group::new(native, self.keys(address).into_iter().filter(is_held), goal) {
            None if !matches!(address.kind(), Kind::RouteTable | Kind::Ingress | Kind::Release) => Err(refused(address, "is no part of a declared provider network")),
            group => Ok(group),
        }
    }

    // --- [OCCUPANTS]

    pub(crate) async fn others(&self, state: &Snapshot, address: &Address, retiring: &[Retirement], failed: Option<&ObjectReference>) -> Result<BTreeSet<String>, DeploymentError> {
        let (Segment::Network(name), Kind::Network | Kind::Subnet) = (address.root(), address.kind()) else { return Ok(BTreeSet::new()) };
        let Some(part) = failed.or_else(|| state.object(address)) else { return Ok(BTreeSet::new()) };
        let network = self.provided().find(|network| network.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?;
        let client = self.client(network, state).await?;
        let occupants = match address.kind() {
            Kind::Network => client.contents(&part.identity.id).await?,
            _ => {
                let whole = state.outputs::<NetworkPart>(&(&network.id).into()).ok_or_else(|| refused(address, "has no recorded parent network"))?;
                client.occupants(&whole.object.identity.id, &part.identity.id).await?
            }
        };
        if occupants.is_empty() || failed.is_some() {
            return Ok(occupants.iter().map(ToString::to_string).collect());
        }
        let peerings = state.resources().filter(|part| address.kind() == Kind::Network && part.kind() == Kind::Peering).flat_map(|part| self.keys(part));
        let peerings = self.open(state.into()).await?.observe(peerings).await?;
        let recorded = state.records.keys().filter_map(|part| state.outputs::<NetworkPart>(part)).map(|outputs| outputs.object.identity.id.as_str());
        let known = recorded.chain(peerings.values().map(|peering| peering.identity.id.as_str())).collect::<BTreeSet<_>>();
        let retired = retiring.iter().filter(|request| provider(&request.capacity) == Some(client.provider())).filter_map(|request| {
            let machine = Address::from(&request.machine);
            let removed = || state.record(&machine)?.removed()?.outputs_of::<Retirement>()?.object.as_ref();
            state.removable(&machine).or_else(removed).filter(|object| {
                object.owner.is_some()
                    && is_same(client.provider(), &object.identity.id, request.provider_id.as_ref())
                    && part.account.as_ref().zip(object.account.as_ref()).is_none_or(|(network_account, machine_account)| network_account == machine_account)
            })
        });
        let retired = retired.collect::<Vec<_>>();
        let leaves = |occupant: &Occupant| match occupant {
            Occupant::Machine(identity) => retired.iter().any(|object| is_same(client.provider(), &object.identity.immutable, &identity.immutable)),
            Occupant::Subnet(id) | Occupant::NatGateway(id) | Occupant::Peering(id) => known.contains(id.as_str()),
            Occupant::Other(_) => false,
        };
        Ok(occupants.iter().filter(|occupant| !leaves(occupant)).map(ToString::to_string).collect())
    }

    // --- [RECONCILIATION]

    pub(crate) fn attachment(&self, member: &Id<{ Kind::Machine }>, identities: Identities<'_>) -> Result<Option<NetworkAttachment>, DeploymentError> {
        let joined = self.declarations.environment.subnets_for(member).find_map(|(network, subnet)| Some((Address::from(&network.id), subnet, Place::from(network.provider.as_ref()?).provider())));
        let Some((whole, Subnet { cidr, ipv6, .. }, provider)) = joined else { return Ok(None) };
        let ends = [whole.child(Segment::Subnet(*cidr)), whole];
        let [subnet, network] = ends.try_map(|end| identities.object(&end).ok_or_else(|| refused(&end, format!("has no native identity that {member} could join"))))?;
        let ipv6 = ipv6.map(|access| match access {
            zirbana::network::Ipv6Access::Internal => AddressScope::Private,
            zirbana::network::Ipv6Access::External => AddressScope::Public,
        });
        Ok(Some(NetworkAttachment { provider, network: network.identity.id.clone(), subnet: subnet.identity.id.clone(), ip_forwarding: self.forwards(member.name()), ipv6 }))
    }

    pub(crate) async fn converge(
        &self,
        login: Option<&zirbana_ssh::Client>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        state: &Snapshot,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let native = self.open(Identities::of(state, step)).await?;
        let Some(group) = self.group(&native, address, Goal::Declared)? else { return Ok(Outputs::default()) };
        if let [Segment::Machine(host), Segment::Forwarding] = address.segments() {
            self.forward(host, login, &group, state, step).await?;
        }
        let declared = self.parts.get(address).and_then(|part| part.origin).unwrap_or(&Origin::Create);
        let acquired = state.acquired(address, declared, Some(group.provider()))?;
        let Settlement { object, provenance } = group.settle(step, acquired).await?;
        let recovered = (provenance == Provenance::Recovered).then(|| Origin::Adopt(Adoption { id: object.identity.id.clone(), .. }));
        let origin = state.origin(address, recovered.as_ref().unwrap_or(declared));
        Ok(NetworkPart::complete(Supplied { object, origin, details: NetworkDetails { default: provenance == Provenance::Default } }, ()))
    }

    fn forwarding(&self, host: &Name, state: &Snapshot) -> Option<(String, BTreeSet<IpNet>)> {
        let address = machine_address(host, Some(Segment::Forwarding));
        let declared = self.next_hops.get(host).into_iter().flatten().map(|(.., to)| *to);
        let former = self.left_behind(state, &address).flat_map(destinations);
        self.memberships.contains_key(host).then(|| (ownership::forwarding(&self.declarations.project()), declared.chain(former).collect()))
    }

    async fn forward(&self, host: &Name, login: Option<&zirbana_ssh::Client>, group: &Group<'_>, state: &Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        if let Some((client, (profile, destinations))) = login.zip(self.forwarding(host, state)) {
            step.admit().await?;
            let machine = zirbana_machine::Machine::from(client.clone());
            sysctl::reconcile(&machine, &profile, &kernel_settings(&destinations)).await?;
            docker::accept_forwarding(&machine, destinations).await?;
        }
        let is_ours = Identities::of(state, step).object(&machine_address(host, None)).is_some_and(|server| server.owner.is_some())
            && self.declarations.environment.machines.iter().any(|machine| machine.id.name() == host && machine.origin == Origin::Create);
        let is_reached = group.current().await?.is_some_and(|members| members.observed.is_settled());
        (is_reached || is_ours).ok_or_else(|| unsupported_by(host, "the engine cannot change forwarding on a borrowed interface"))
    }

    // --- [REMOVAL]

    pub(crate) fn obsolete(&self, state: &Snapshot) -> BTreeSet<Address> {
        let is_declared = |network: &Name| self.outline.spec(network.as_ref()).is_some();
        let is_obsolete = |address: &Address| match address.segments() {
            [Segment::Network(local), Segment::Peering(peer)] => is_declared(local) && is_declared(peer) && !self.parts.contains_key(address),
            [Segment::Machine(host), Segment::Forwarding] => !self.forwards(host) && self.memberships.contains_key(host) && self.left_behind(state, address).next().is_none(),
            [Segment::Network(name), Segment::Subnet(cidr), ..] => self.outline.spec(name.as_ref()).is_some_and(|spec| spec.takes_over(cidr)),
            _ => false,
        };
        state.records.iter().filter(|(address, record)| !record.is_vacant() && is_obsolete(address)).map(|(address, _)| address.clone()).collect()
    }

    fn left_behind<'state>(&self, state: &'state Snapshot, forwarding: &Address) -> impl Iterator<Item = &'state Request<Infrastructure>> {
        let is_left = |address: &Address| matches!(address.segments(), [Segment::Network(_), Segment::Subnet(_), Segment::RouteTable]) && !self.parts.contains_key(address);
        state.records.iter().filter(move |(address, _)| is_left(address)).flat_map(|(_, record)| record.live()).filter(move |request| request.dependencies.contains(forwarding))
    }

    async fn replaced(&self, state: &Snapshot, network: &Vpc) -> Result<BTreeSet<Address>, DeploymentError> {
        let whole = Address::from(&network.id);
        let obsolete = self.obsolete(state).into_iter().filter(|address| whole.contains(address) && address.kind() != Kind::Peering).collect::<BTreeSet<_>>();
        for address in &obsolete {
            let outputs = state.outputs::<NetworkPart>(address);
            let reason = match state.record(address) {
                _ if let Some(protected) = state.protection(address) => Some(format!("{protected} is protected")),
                Some(record) if let (None, None, Some(left)) = (&record.current, record.open(), record.abandoned.first()) =>
                    Some(format!("a failed order left it. Name `{}` with `destroy --delete` to remove it", address.child(Segment::Order(left.id)))),
                Some(record) if record.current.is_none() || record.open().is_some_and(|open| open.action != Action::Remove) => Some("a request for it is unfinished".to_owned()),
                _ if outputs.is_some_and(|outputs| outputs.object.owner.is_none() || matches!(outputs.origin, Origin::Adopt(_))) => Some("this environment did not create it".to_owned()),
                _ if outputs.is_some_and(|outputs| outputs.details.default) => Some("the default subnet belongs to its network".to_owned()),
                _ if let Some(consumer) = consumer(state, address, &obsolete) => Some(format!("{consumer} needs it")),
                _ => {
                    let staying = self.others(state, address, &[], None).await?;
                    (!staying.is_empty()).then(|| format!("it holds {}", staying.iter().join(", ")))
                }
            };
            reason.map_or(Ok(()), |reason| Err(refused(address, format!("has to leave first, as a new subnet takes over its range, and {reason}"))))?;
        }
        Ok(obsolete)
    }

    pub(crate) async fn find(&self, state: &Snapshot, address: &Address) -> Result<Option<String>, DeploymentError> {
        let native = self.open(state.into()).await?;
        let Some(group) = self.group(&native, address, Goal::Absent)? else { return Ok(None) };
        Ok(group.recorded(state.object(address).cloned()).await?.map(|members| members.identity.id))
    }

    pub(crate) async fn retire(&self, connections: &Connections<'_>, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Declarations { document, environment, ingress } = self.declarations;
        if let [Segment::Machine(host), Segment::Forwarding] = step.change.address.segments()
            && let Some(machine) = environment.machines.iter().find(|machine| machine.id.name() == host && state.hosts.contains_key(host) && state.availability(machine).retains_work())
        {
            let machine = zirbana_machine::Machine::from(connections.client(machine, state).await?);
            step.admit().await?;
            step.bounded(stop_forwarding(&machine, connections.project)).await??;
        }
        let (address, recorded) = (&step.change.address, state.declaration(environment));
        let networks = recorded.networks.into_iter().filter(|network| self.outline.spec(network.id.name().as_ref()).is_some()).collect();
        let environment = Environment { networks, ..recorded };
        let earlier = Topology::new(document, &environment, self.accounts, ingress);
        let native = earlier.open(Identities::of(state, step)).await?;
        if let Some(group) = earlier.group(&native, address, Goal::Absent)? {
            group.remove(step, state.object(address).cloned()).await?;
        }
        Ok(Outputs::default())
    }
}

// --- [SPECIFICATIONS]

fn admitted(protocols: impl IntoIterator<Item = Protocol>, sources: impl IntoIterator<Item = IpNet, IntoIter: Clone>) -> BTreeSet<IngressRule> {
    protocols.into_iter().cartesian_product(sources).map(|(protocol, source)| IngressRule { protocol, source }).collect()
}

pub(crate) const fn ipv6_access(access: zirbana::network::Ipv6Access) -> Ipv6Access {
    match access {
        zirbana::network::Ipv6Access::Internal => Ipv6Access::Internal,
        zirbana::network::Ipv6Access::External => Ipv6Access::External,
    }
}

fn declared(network: &Vpc, admission: (Uuid, Option<BTreeSet<IngressRule>>)) -> NetworkSpec { specification(network, admission, |_, declared| declared.clone(), |_, _| BTreeSet::new()) }

fn specification(
    network: &Vpc,
    (owner, ingress): (Uuid, Option<BTreeSet<IngressRule>>),
    origin: impl Fn(&Address, &Origin) -> Origin,
    withdrawn: impl Fn(&Address, &Subnet) -> BTreeSet<IpNet>,
) -> NetworkSpec {
    let whole = Address::from(&network.id);
    let source = |address: &Address, declared: &Origin| match origin(address, declared) {
        Origin::Create => Source::Create,
        Origin::Existing(id) => Source::Read(id),
        Origin::Adopt(Adoption { id, mark }) => Source::Adopt { id, mark },
    };
    let subnets = network.subnets.iter().map(|subnet| {
        let address = whole.child(Segment::Subnet(subnet.cidr));
        let nat = subnet.nat.as_ref().map(|nat| NatSpec {
            source: source(&address.child(Segment::Gateway), &nat.origin),
            uplink: nat.uplink,
            size: nat.size,
            addresses: nat.addresses.iter().copied().collect(),
            ..NatSpec::default()
        });
        let declared = subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string())));
        let members = subnet.machines.iter().map(|member| match member {
            MachineReference::Machine(machine) => machine.name().to_string(),
            MachineReference::Pool(pool) => pool.to_string(),
        });
        let spec = SubnetSpec {
            source: source(&address, &subnet.origin),
            location: subnet.location.as_ref().map(ToString::to_string),
            ipv6: subnet.ipv6.map(ipv6_access),
            machines: members.collect(),
            routes: withdrawn(&address, subnet).into_iter().map(|to| (to, None)).chain(declared).collect(),
            nat,
        };
        (subnet.cidr, spec)
    });
    NetworkSpec {
        owner,
        source: source(&whole, &network.origin),
        prefixes: network.blocks.iter().copied().collect(),
        ipv6: network.ipv6,
        subnets: subnets.collect(),
        peers: network.peers.iter().map(|peer| peer.name().to_string()).collect(),
        ingress,
    }
}

// --- [HOSTS]

pub(crate) async fn stop_forwarding(machine: &zirbana_machine::Machine, project: &Project) -> Result<(), MachineError> {
    let (profile, settings) = (ownership::forwarding(project), kernel_settings(&INTERNET.into()));
    let Some(installed) = sysctl::observe(machine, &profile, []).await?.profile else { return Ok(()) };
    let (installed, kept) = (String::from_utf8_lossy(&installed), sysctl::kept_by_others(machine, &profile, &settings).await?);
    let ended = INTERNET.into_iter().filter(|family| installed.contains(forwarding_key(*family)) && !kept.contains(forwarding_key(*family)));
    docker::drop_forwarding(machine, ended).await?;
    sysctl::reconcile(machine, &profile, &BTreeMap::new()).await.map(drop)
}

// --- [WORK]

fn kernel_settings(destinations: &BTreeSet<IpNet>) -> BTreeMap<&'static str, String> { destinations.iter().map(|to| (forwarding_key(*to), "1".to_owned())).collect() }

fn destinations(request: &Request<Infrastructure>) -> impl Iterator<Item = IpNet> { NetworkPart::work(&request.work).into_iter().flat_map(NetworkPart::destinations) }
