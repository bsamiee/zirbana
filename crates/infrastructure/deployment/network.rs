use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::machine::{self, MachineReference, Retirement};
use zirbana::network::{INTERNET, Mesh, Subnet, Vpc, Wireguard};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana::{environment::Environment, names::Name};
use zirbana_accounts::ObjectReference;
use zirbana_compute::machines::{AddressScope, NetworkAttachment};
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_machine::{MachineError, docker};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::parts::Provenance;
use zirbana_virtual_networks::resources::{IngressRule, Ipv6Access, Machine, Occupant, Protocol};
use zirbana_virtual_networks::topology::{self, NatSpec, NetworkSpec, Part, ResourceKey, Source, SubnetSpec};

use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::accounts::credentials::supplier;
use crate::accounts::providers::network_capabilities;
use crate::errors::{refused, unsupported_by};
use crate::host::ownership;
use crate::operator::Operator;
use crate::state::Identities;
use crate::state::Snapshot;
use crate::state::work::networks::{NetworkDetails, NetworkPart};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Supplied};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod certificates;
pub(crate) mod connectivity;
pub(crate) mod ingress;
pub(crate) mod meshes;
pub(crate) mod observation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

impl Operator<'_> {
    pub(crate) fn network_owner(&self, network: &Name) -> Uuid { Uuid::new_v5(&ownership::owner(&self.project), network.as_ref().as_bytes()) }

    fn operator_rules(&self, network: &Vpc) -> BTreeSet<IngressRule> {
        let ports = self.environment.public_ssh(network).map(|(_, port)| Protocol::Tcp(port.get().into())).unique();
        admitted(ports, self.environment.operator_ranges(Some(network)).iter().map(IpNet::trunc))
    }

    fn mesh_rules(&self, network: &Vpc) -> BTreeSet<IngressRule> {
        let port = self.mesh().and_then(|mesh| if let Mesh::Wireguard(Wireguard { port, .. }) = mesh { Some(Protocol::Udp(port.get().into())) } else { None });
        let beside = self.environment.networks.iter().filter(|other| other.id == network.id || network.is_peered_with(other));
        let beside = beside.flat_map(|network| self.environment.members(network)).map(|machine| &machine.id).collect::<BTreeSet<_>>();
        let is_guarded = self.environment.members(network).any(|machine| machine.capacity.security_groups().is_empty());
        let is_dialed = is_guarded && self.environment.hosts().any(|machine| !beside.contains(&machine.id));
        admitted(port.filter(|_| is_dialed), INTERNET)
    }
}

// --- [TOPOLOGY]

pub(crate) struct Topology<'run> {
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    outline: topology::Topology<()>,
    pub parts: BTreeMap<Address, NetworkPart>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn topology<'run>(&'run self, state: &'run Snapshot, ingress: Option<&Ingress>) -> Topology<'run> {
        let specifications = self.provided_networks().filter_map(|network| {
            let public = || admitted(self.environment.ingress_ports(network, ingress).map(|port| Protocol::Tcp(port.into())), INTERNET);
            let rules = (network.origin == Origin::Create).then(|| [self.operator_rules(network), public(), self.mesh_rules(network)].into_iter().flatten().collect());
            let spec = NetworkSpec { owner: self.network_owner(network.id.name()), ingress: rules, ..specification(network, state) };
            Some((network.id.name().to_string(), network_capabilities(network.provider.as_ref()?), spec))
        });
        let outline = topology::Topology::outline(specifications);

        // --- [PARTS]

        let networks = self.provided_networks().flat_map(|network| {
            let name = network.id.name();
            let subnets = network.subnets.iter().flat_map(move |subnet| {
                let gateway = subnet.nat.as_ref().map(|nat| (StepKind::Gateway(name, &subnet.cidr), Some(&nat.origin), None));
                [(StepKind::RouteTable(name, &subnet.cidr), None, None), (StepKind::Subnet(name, &subnet.cidr), Some(&subnet.origin), None)].into_iter().chain(gateway)
            });
            subnets.chain([(StepKind::Firewall(name), None, None), (StepKind::Network(name), Some(&network.origin), network.provider.as_ref())])
        });
        let peerings = self.provided_networks().array_combinations().filter(|[local, peer]| local.is_peered_with(peer)).map(|[local, peer]| Address::peering(local.id.name(), peer.id.name()));
        let forwarding = self.subnets().flat_map(|(_, subnet)| &subnet.routes).map(|route| StepKind::Forwarding(route.via.name()).into());
        let declared = networks.map(|(kind, origin, provider)| (Address::from(kind), origin, provider)).chain(peerings.chain(forwarding).map(|address| (address, None, None)));
        let parts = declared.filter_map(|(address, origin, provider)| {
            let spec = self.network_keys(&address).iter().find_map(|key| outline.part(key))?;
            Some((address, NetworkPart { spec, provider: provider.cloned(), origin: origin.cloned() }))
        });
        let parts = parts.collect();
        Topology { operator: self, state, outline, parts }
    }

    pub(crate) fn provided_networks(&self) -> impl Iterator<Item = &Vpc> + Clone { self.environment.networks.iter().filter(|network| network.provider.is_some()) }

    fn subnets(&self) -> impl Iterator<Item = (&Vpc, &Subnet)> { self.provided_networks().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet))) }

    fn subnets_of(&self, machine: &Name) -> impl Iterator<Item = (&Vpc, &Subnet)> { self.subnets().filter(move |(_, subnet)| subnet.members().any(|member| member.name() == machine)) }

    fn network_keys(&self, address: &Address) -> Vec<ResourceKey> {
        let key = |network: &Name, part| ResourceKey { part, network: network.to_string() };
        match StepKind::of(address) {
            Some(StepKind::Network(network)) => vec![key(network, Part::Network)],
            Some(StepKind::Firewall(network)) => vec![key(network, Part::Firewall)],
            Some(StepKind::FirewallRelease(network)) => vec![key(network, Part::Ingress)],
            Some(StepKind::Subnet(network, range)) => vec![key(network, Part::Subnet(*range))],
            Some(StepKind::Gateway(network, range)) => vec![key(network, Part::NatGateway(*range))],
            Some(StepKind::RouteTable(network, range)) => vec![key(network, Part::RouteTable(*range))],
            Some(StepKind::Peering(network, peer)) => vec![key(peer, Part::Peering(network.to_string())), key(network, Part::Peering(peer.to_string()))],
            Some(StepKind::Forwarding(host)) => self.subnets_of(host).map(|(network, _)| key(network.id.name(), Part::IpForwarding(host.to_string()))).collect(),
            _ => Vec::new(),
        }
    }
}

impl<'run> Topology<'run> {
    // --- [DECLARATIONS]

    pub(crate) fn joined(&self, machine: &Name) -> impl Iterator<Item = &'run Name> { self.operator.subnets_of(machine).map(|(network, _)| network.id.name()) }

    fn subnet(&self, network: &Name, range: &IpNet) -> Option<&'run Subnet> { self.operator.subnets().find(|(of, subnet)| of.id.name() == network && subnet.cidr == *range).map(|(_, subnet)| subnet) }

    pub(crate) fn uplink(&self, network: &Name, range: &IpNet) -> Option<&'run IpNet> { self.subnet(network, range)?.nat.as_ref()?.uplink.as_ref() }

    pub(crate) fn is_member(&self, network: &Name, range: &IpNet, machine: &Name) -> bool { self.subnet(network, range).is_some_and(|subnet| subnet.members().any(|member| member.name() == machine)) }

    pub(crate) fn routes_through(&self, network: &Name, range: &IpNet, machine: &Name) -> bool {
        self.subnet(network, range).is_some_and(|subnet| subnet.routes.iter().any(|route| route.via.name() == machine))
    }

    fn next_hops(&self) -> impl Iterator<Item = (&'run Name, IpNet)> { self.operator.subnets().flat_map(|(_, subnet)| &subnet.routes).map(|route| (route.via.name(), route.to)) }

    pub(crate) fn forwards(&self, machine: &Name) -> bool { self.next_hops().any(|(gateway, _)| gateway == machine) }

    pub(crate) fn unattachable(&self) -> impl Iterator<Item = (Address, DeploymentError)> {
        self.operator.environment.machines.iter().map(|machine| (&machine.id, self.joined(machine.id.name()).collect_vec())).filter(|(_, networks)| networks.len() > 1).map(|(member, networks)| {
            let reason = format!("subnets of {} require multiple network interfaces", networks.iter().format(" and "));
            (member.into(), unsupported_by(member.name(), reason))
        })
    }

    // --- [ACCOUNTS]

    async fn client(&self, network: &Vpc) -> Result<Arc<dyn Networks>, DeploymentError> {
        let provider = network.provider.as_ref().ok_or_else(|| unsupported_by(network.id.name(), "subnet-scoped routes need a provider"))?;
        let networks = self.operator.accounts.networks(provider, network.id.name()).await?;
        if let Some(Supplied { object, .. }) = self.state.outputs::<NetworkPart>(&(&network.id).into()) {
            networks.verify_scope(&object.identity.id, object.account.as_deref(), object.scope.as_ref()).await?;
        }
        Ok(networks)
    }

    pub(crate) async fn open(&self, identities: Identities<'_>) -> Result<topology::Topology, DeploymentError> {
        let opened = join_all(self.operator.provided_networks().map(async |network| Ok::<_, DeploymentError>((network, self.client(network).await?)))).await;
        self.native(&opened.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?, identities)
    }

    fn native(&self, opened: &[(&Vpc, Arc<dyn Networks>)], identities: Identities<'_>) -> Result<topology::Topology, DeploymentError> {
        let networks = opened.iter().filter_map(|(network, client)| {
            let name = network.id.name();
            let spec = self.outline.spec(name.as_ref())?.clone();
            let subnets = spec.subnets.into_iter().map(|(range, subnet)| {
                let table = StepKind::RouteTable(name, &range).into();
                let recorded = self.state.record(&table).into_iter().flat_map(Record::requests).flat_map(destinations).collect::<BTreeSet<_>>();
                let current = self.parts.get(&table).map_or_default(|part| part.destinations().collect::<BTreeSet<_>>());
                let routes = (&recorded - &current).into_iter().map(|to| (to, None)).chain(subnet.routes).collect();
                (range, SubnetSpec { routes, ..subnet })
            });
            let subnets = subnets.collect();
            let peers = spec.peers.into_iter().filter(|peer| opened.iter().any(|(other, _)| other.id.name().as_ref() == peer)).collect();
            Some((name.to_string(), Arc::clone(client), NetworkSpec { subnets, peers, ..spec }))
        });
        let machines = self.operator.environment.machines.iter().filter_map(|host| {
            let ObjectReference { identity, owner, .. } = identities.object(&(&host.id).into())?;
            let zone = host.capacity.provider_scope().and_then(|scope| scope.location.zone()).map(str::to_owned);
            Some((host.id.name().to_string(), Machine { identity: identity.clone(), owner: *owner, zone }))
        });
        Ok(topology::Topology::new(networks, machines.collect())?)
    }

    pub(crate) fn components(&self, native: &topology::Topology, address: &Address) -> Result<Vec<ResourceKey>, DeploymentError> {
        let declared = native.keys();
        let is_held = |key: &ResourceKey| native.supplier(&key.network).is_some() && (matches!(key.part, Part::Peering(_) | Part::IpForwarding(_)) || declared.contains(key));
        let keys = self.operator.network_keys(address).into_iter().filter(is_held).collect_vec();
        let is_known = !keys.is_empty() || matches!(address.kind(), Kind::RouteTable | Kind::Ingress | Kind::Release);
        is_known.then_some(keys).ok_or_else(|| refused(address, "is no part of a declared provider network"))
    }

    // --- [OCCUPANTS]

    pub(crate) async fn others(&self, address: &Address, retiring: &[Retirement], failed: Option<&ObjectReference>) -> Result<BTreeSet<String>, DeploymentError> {
        let (name, is_whole) = match StepKind::of(address) {
            Some(StepKind::Network(name)) => (name, true),
            Some(StepKind::Subnet(name, _)) => (name, false),
            _ => return Ok(BTreeSet::new()),
        };
        let state = self.state;
        let Some(part) = failed.or_else(|| state.object(address)) else { return Ok(BTreeSet::new()) };
        let network = self.operator.provided_networks().find(|network| network.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?;
        let client = self.client(network).await?;
        let occupants = if is_whole {
            client.contents(&part.identity.id).await?
        } else {
            let whole = state.outputs::<NetworkPart>(&(&network.id).into()).ok_or_else(|| refused(address, "has no recorded parent network"))?;
            client.occupants(&whole.object.identity.id, &part.identity.id).await?
        };
        if occupants.is_empty() || failed.is_some() {
            return Ok(occupants.iter().map(ToString::to_string).collect());
        }
        let peerings = state.resources().filter(|part| is_whole && part.kind() == Kind::Peering).flat_map(|part| self.operator.network_keys(part));
        let peerings = self.open(state.into()).await?.observe(peerings).await?;
        let recorded = state.records.keys().filter_map(|part| state.outputs::<NetworkPart>(part)).map(|outputs| outputs.object.identity.id.as_str());
        let known = recorded.chain(peerings.values().map(|peering| peering.identity.id.as_str())).collect::<BTreeSet<_>>();
        let retired = retiring.iter().filter(|request| provider(&request.capacity) == Some(client.provider())).filter_map(|request| {
            let machine = Address::from(&request.machine);
            let removed = || state.record(&machine)?.removed()?.outputs_of::<Retirement>()?.as_ref();
            state.removable(&machine).or_else(removed).filter(|object| {
                object.owner.is_some()
                    && object.identity.id.eq_ignore_ascii_case(request.provider_id.as_ref())
                    && part.account.as_ref().zip(object.account.as_ref()).is_none_or(|(network_account, machine_account)| network_account == machine_account)
            })
        });
        let retired = retired.collect::<Vec<_>>();
        let leaves = |occupant: &Occupant| match occupant {
            Occupant::Machine(identity) => retired.iter().any(|object| object.identity.immutable.eq_ignore_ascii_case(&identity.immutable)),
            Occupant::Subnet(id) | Occupant::NatGateway(id) | Occupant::Peering(id) => known.contains(id.as_str()),
            Occupant::Other(_) => false,
        };
        Ok(occupants.iter().filter(|occupant| !leaves(occupant)).map(ToString::to_string).collect())
    }

    // --- [RECONCILIATION]

    pub(crate) fn attachment(&self, member: &Id<{ Kind::Machine }>, identities: Identities<'_>) -> Result<Option<NetworkAttachment>, DeploymentError> {
        let joined =
            self.operator.environment.subnets_for(member).find_map(|(network, subnet)| Some((Address::from(&network.id), subnet, supplier(network.provider.as_ref()?.provider_scope().location).0)));
        let Some((whole, Subnet { cidr, ipv6, .. }, provider)) = joined else { return Ok(None) };
        let ends = [whole.child(Segment::Subnet(*cidr)), whole];
        let [subnet, network] = ends.try_map(|end| identities.object(&end).ok_or_else(|| refused(&end, format!("has no native identity that {member} could join"))))?;
        let ipv6 = ipv6.map(|access| match access {
            zirbana::network::Ipv6Access::Internal => AddressScope::Private,
            zirbana::network::Ipv6Access::External => AddressScope::Public,
        });
        Ok(Some(NetworkAttachment { provider, network: network.identity.id.clone(), subnet: subnet.identity.id.clone(), ip_forwarding: self.forwards(member.name()), ipv6 }))
    }

    pub(crate) async fn converge(&self, login: Option<&zirbana_ssh::Client>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (address, state) = (&step.change.address, self.state);
        let native = self.open(Identities::of(state, step)).await?;
        let keys = self.components(&native, address)?;
        let Some(client) = keys.first().and_then(|key| native.supplier(&key.network)) else { return Ok(Outputs::default()) };
        if let Some(StepKind::Forwarding(host)) = StepKind::of(address) {
            self.forward(host, login, &native, &keys, step).await?;
        }
        let declared = self.parts.get(address).and_then(|part| part.origin.as_ref()).unwrap_or(&Origin::Create);
        let acquired = state.acquired(address, declared, Some(client.provider()))?;
        let Some((object, provenance)) = native.settle(step, &keys, acquired.as_ref()).await? else { return Ok(Outputs::default()) };
        let recovered = (provenance == Provenance::Recovered).then(|| Origin::Adopt { id: object.identity.id.clone(), mark: None });
        let origin = state.origin(address, recovered.as_ref().unwrap_or(declared));
        Ok(Outputs::of::<NetworkPart>(Supplied { object, origin, details: NetworkDetails { default: provenance == Provenance::Default } }))
    }

    fn forwarding(&self, host: &Name) -> Option<(String, BTreeSet<IpNet>)> {
        let declared = self.next_hops().filter(|(gateway, _)| *gateway == host).map(|(_, to)| to);
        let former = self.left_behind(StepKind::Forwarding(host).into()).flat_map(destinations);
        self.joined(host).next().map(|_| (ownership::forwarding(&self.operator.project), declared.chain(former).collect()))
    }

    async fn forward(
        &self,
        host: &Name,
        login: Option<&zirbana_ssh::Client>,
        native: &topology::Topology,
        keys: &[ResourceKey],
        step: &Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        if let Some((client, (profile, destinations))) = login.zip(self.forwarding(host)) {
            step.admit().await?;
            let machine = zirbana_machine::Machine::from(client.clone());
            sysctl::reconcile(&machine, &profile, &kernel_settings(&destinations)).await?;
            docker::accept_forwarding(&machine, destinations).await?;
        }
        let is_ours = Identities::of(self.state, step).object(&StepKind::Machine(host).into()).is_some_and(|server| server.owner.is_some())
            && self.operator.find::<machine::Machine>(host).is_some_and(|machine| machine.origin == Origin::Create);
        let observed = native.observe(keys.iter().cloned()).await?;
        let mut compared = native.compare(keys.iter().cloned(), &observed);
        let is_reached = keys.iter().any(|key| observed.contains_key(key)) && compared.all(|(_, action, comparison)| action.is_none() && comparison.refusal.is_none());
        (is_reached || is_ours).ok_or_else(|| unsupported_by(host, "the engine cannot change forwarding on a borrowed interface"))
    }

    // --- [REMOVAL]

    pub(crate) fn obsolete(&self) -> BTreeSet<Address> {
        let is_declared = |network: &Name| self.outline.spec(network.as_ref()).is_some();
        let is_obsolete = |address: &Address| match StepKind::of(address) {
            Some(StepKind::Peering(local, peer)) => is_declared(local) && is_declared(peer) && !self.parts.contains_key(address),
            Some(StepKind::Forwarding(host)) => !self.forwards(host) && self.joined(host).next().is_some() && self.left_behind(address.clone()).next().is_none(),
            Some(StepKind::Subnet(name, range) | StepKind::Gateway(name, range) | StepKind::RouteTable(name, range)) => self.outline.spec(name.as_ref()).is_some_and(|spec| spec.takes_over(range)),
            _ => false,
        };
        self.state.records.iter().filter(|(address, record)| !record.is_vacant() && is_obsolete(address)).map(|(address, _)| address.clone()).collect()
    }

    fn left_behind(&self, forwarding: Address) -> impl Iterator<Item = &'run Request<Infrastructure>> {
        let is_left = |address: &Address| matches!(StepKind::of(address), Some(StepKind::RouteTable(..))) && !self.parts.contains_key(address);
        self.state.records.iter().filter(move |(address, _)| is_left(address)).flat_map(|(_, record)| record.live()).filter(move |request| request.dependencies.contains(&forwarding))
    }

    async fn replaced(&self, network: &Vpc) -> Result<BTreeSet<Address>, DeploymentError> {
        let (state, whole) = (self.state, Address::from(&network.id));
        let obsolete = self.obsolete().into_iter().filter(|address| whole.contains(address) && address.kind() != Kind::Peering).collect::<BTreeSet<_>>();
        for address in &obsolete {
            let outputs = state.outputs::<NetworkPart>(address);
            let reason = match state.record(address) {
                _ if let Some(protected) = state.protection(address) => Some(format!("{protected} is protected")),
                Some(record) if let (None, None, Some(left)) = (&record.current, record.open(), record.abandoned.first()) =>
                    Some(format!("a failed order left it. Name `{}` with `destroy --delete` to remove it", address.child(Segment::Order(left.id)))),
                Some(record) if record.current.is_none() || record.open().is_some_and(|open| open.action != Action::Remove) => Some("a request for it is unfinished".to_owned()),
                _ if outputs.is_some_and(|outputs| outputs.object.owner.is_none() || matches!(outputs.origin, Origin::Adopt { .. })) => Some("this environment did not create it".to_owned()),
                _ if outputs.is_some_and(|outputs| outputs.details.default) => Some("the default subnet belongs to its network".to_owned()),
                _ if let Some(consumer) = state.consumers(address, &obsolete).next() => Some(format!("{consumer} needs it")),
                _ => {
                    let staying = self.others(address, &[], None).await?;
                    (!staying.is_empty()).then(|| format!("it holds {}", staying.iter().join(", ")))
                }
            };
            reason.map_or(Ok(()), |reason| Err(refused(address, format!("has to leave first, as a new subnet takes over its range, and {reason}"))))?;
        }
        Ok(obsolete)
    }

    pub(crate) async fn find(&self, address: &Address) -> Result<Option<String>, DeploymentError> {
        let native = self.open(self.state.into()).await?;
        let found = join_all(self.components(&native, address)?.iter().map(|key| native.recorded(key, self.state.object(address)))).await;
        Ok(found.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().map(|found| found.identity.id).next())
    }

    pub(crate) async fn withdraw(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, address: &Address, object: Option<&ObjectReference>, is_adopted: bool) -> Result<(), DeploymentError> {
        let native = self.open(Identities::of(self.state, step)).await?;
        let keys = self.components(&native, address)?;
        let withdrawn = match object.filter(|_| is_adopted) {
            Some(object) => native.release(step, &keys, object).await,
            None => native.remove(step, &keys, object).await,
        };
        Ok(withdrawn?)
    }

    pub(crate) async fn retire(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (self.state, &step.change.address);
        let gateway = if let Some(StepKind::Forwarding(host)) = StepKind::of(address) { self.operator.find::<machine::Machine>(host) } else { None };
        if let Some(machine) = gateway.filter(|machine| state.hosts.contains_key(&machine.id) && state.availability(machine).retains_work()) {
            let machine = zirbana_machine::Machine::from(self.operator.client(machine, state).await?);
            step.admit().await?;
            step.bounded(self.operator.stop_forwarding(&machine)).await??;
        }
        let recorded = state.declaration(self.operator.environment);
        let networks = recorded.networks.into_iter().filter(|network| self.outline.spec(network.id.name().as_ref()).is_some()).collect();
        let environment = Environment { networks, ..recorded };
        self.operator.with_environment(&environment).topology(state, None).withdraw(step, address, state.object(address), false).await?;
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

fn specification(network: &Vpc, state: &Snapshot) -> NetworkSpec {
    let name = network.id.name();
    let source = |kind: StepKind<'_>, declared: &Origin| match state.origin(&kind.into(), declared) {
        Origin::Create => Source::Create,
        Origin::Existing(id) => Source::Read(id),
        Origin::Adopt { id, mark } => Source::Adopt { id, mark },
    };
    let subnets = network.subnets.iter().map(|subnet| {
        let nat = subnet.nat.as_ref().map(|nat| NatSpec {
            source: source(StepKind::Gateway(name, &subnet.cidr), &nat.origin),
            uplink: nat.uplink,
            size: nat.size,
            addresses: nat.addresses.iter().copied().collect(),
            ..NatSpec::default()
        });
        let members = subnet.machines.iter().map(|member| match member {
            MachineReference::Machine(machine) => machine.name().to_string(),
            MachineReference::Pool(pool) => pool.to_string(),
        });
        let spec = SubnetSpec {
            source: source(StepKind::Subnet(name, &subnet.cidr), &subnet.origin),
            location: subnet.location.as_ref().map(ToString::to_string),
            ipv6: subnet.ipv6.map(ipv6_access),
            machines: members.collect(),
            routes: subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string()))).collect(),
            nat,
        };
        (subnet.cidr, spec)
    });
    NetworkSpec {
        owner: Uuid::nil(),
        source: source(StepKind::Network(name), &network.origin),
        prefixes: network.blocks.iter().copied().collect(),
        ipv6: network.ipv6,
        subnets: subnets.collect(),
        peers: network.peers.iter().map(|peer| peer.name().to_string()).collect(),
        ingress: (network.origin == Origin::Create).then(BTreeSet::new),
    }
}

// --- [HOSTS]

impl Operator<'_> {
    pub(crate) async fn stop_forwarding(&self, machine: &zirbana_machine::Machine) -> Result<(), MachineError> {
        let profile = ownership::forwarding(&self.project);
        let kernel = sysctl::observe(machine, &profile, []).await?;
        let Some(installed) = kernel.profile.as_deref().map(String::from_utf8_lossy) else { return Ok(()) };
        let ended = INTERNET.into_iter().filter(|family| installed.contains(forwarding_key(*family)) && !kernel.is_kept(forwarding_key(*family), "1"));
        docker::drop_forwarding(machine, ended).await?;
        sysctl::reconcile(machine, &profile, &BTreeMap::new()).await.map(drop)
    }
}

// --- [WORK]

fn kernel_settings(destinations: &BTreeSet<IpNet>) -> BTreeMap<&'static str, String> { destinations.iter().map(|to| (forwarding_key(*to), "1".to_owned())).collect() }

fn destinations(request: &Request<Infrastructure>) -> impl Iterator<Item = IpNet> { request.work_of::<NetworkPart>().into_iter().flat_map(NetworkPart::destinations) }
