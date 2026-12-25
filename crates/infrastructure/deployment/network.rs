use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::join_all;
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Identity, Lookup, Provider, Recorded, Scope, Supplier};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_virtual_networks::Networks;
use zirbana_virtual_networks::group::{Goal, Group, Members};
use zirbana_virtual_networks::resources::{IngressRule, Machine};
use zirbana_virtual_networks::topology::{self, Action, NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};

use self::internet_access::InternetAccess;
use crate::accounts::Accounts;
use crate::state::{Snapshot, object};
use crate::storage::refused;
use crate::suppliers::unsupported_by;
use crate::{DeploymentError, ownership};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connectivity;
pub mod internet_access;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADOPTED: &str = "adopted";

const PROVIDER: &str = "provider";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub observed: Observed,
    pub changes: Vec<(ResourceKey, Action)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet_access: Option<InternetAccess>,
}

pub(crate) struct Declared<'deployment> {
    pub address: Address,
    pub origin: Option<&'deployment Origin>,
    pub work: Value,
}

#[derive(Clone, Copy)]
pub(crate) struct Topology<'deployment> {
    pub backend: &'deployment Name,
    pub environment: &'deployment Environment,
    pub accounts: &'deployment Accounts,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'deployment> Topology<'deployment> {
    fn owner(&self, network: &Name) -> Uuid { Uuid::new_v5(&ownership::owner(&ownership::project(self.backend, self.environment.id.name())), network.to_string().as_bytes()) }

    pub(crate) fn owners(&self) -> impl Iterator<Item = Uuid> { self.provided().map(|network| self.owner(network.id.name())) }

    pub(crate) fn provided(&self) -> impl Iterator<Item = &'deployment Vpc> + use<'deployment> { self.environment.networks.iter().filter(|network| network.provider.is_some()) }

    fn declared(&self, name: &Name) -> Option<&'deployment Vpc> { self.provided().find(|network| network.id.name() == name) }

    async fn clients(&self) -> Vec<(&'deployment Vpc, Result<Arc<dyn Networks>, DeploymentError>)> {
        let clients = self.environment.networks.iter().map(async |declared| match &declared.provider {
            Some(provider) => Some((declared, self.accounts.networks(provider, declared.id.name()).await.map_err(DeploymentError::from))),
            None => declared.subnets.iter().any(|subnet| !subnet.routes.is_empty()).then(|| (declared, Err(unsupported_by(declared.id.name(), "subnet-scoped routes need a provider")))),
        });
        join_all(clients).await.into_iter().flatten().collect()
    }

    fn native(&self, clients: Vec<(&'deployment Vpc, Arc<dyn Networks>)>, state: Option<&Snapshot>, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>) -> Result<topology::Topology, DeploymentError> {
        let ids = clients.iter().map(|(declared, _)| &declared.id).collect::<BTreeSet<_>>();
        let specs = clients.iter().map(|(declared, _)| {
            let subnets = declared.subnets.iter().map(|subnet| {
                let routes = subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string())));
                let table = Address::from(&declared.id).child(Segment::Subnet(subnet.cidr)).child(Segment::RouteTable);
                let requests = state.and_then(|state| state.record(&table)).into_iter().flat_map(|record| record.standing.iter().chain(&record.latest));
                let recorded = requests.map(|request| serde_path_to_error::deserialize::<_, BTreeSet<IpNet>>(&request.work)).collect::<Result<Vec<_>, _>>()?;
                let withdrawn = recorded.into_iter().flatten().map(|destination| (destination, None));
                let nat = subnet.nat.as_ref().map(|nat| NatSpec { source: source(&nat.origin), size: nat.size, addresses: nat.address.into_iter().collect(), ..NatSpec::default() });
                let spec = SubnetSpec {
                    source: source(&subnet.origin),
                    location: subnet.location.clone(),
                    machines: subnet.machines.iter().map(|machine| machine.name().to_string()).collect(),
                    routes: withdrawn.chain(routes).collect(),
                    nat,
                };
                Ok((subnet.cidr, spec))
            });
            let spec = NetworkSpec {
                owner: self.owner(declared.id.name()),
                source: source(&declared.origin),
                prefixes: declared.blocks.iter().copied().collect(),
                subnets: subnets.collect::<Result<_, DeploymentError>>()?,
                peers: declared.peers.iter().filter(|peer| ids.contains(peer)).map(|peer| peer.name().to_string()).collect(),
                ingress: (declared.origin == Origin::Create).then(|| rules(declared)),
            };
            Ok(spec)
        });
        let specs = specs.collect::<Result<Vec<_>, DeploymentError>>()?;
        let networks = iter::zip(clients, specs).map(|((declared, networks), spec)| (declared.id.name().to_string(), networks, spec));
        Ok(topology::Topology::new(networks, state.map(|state| self.machines(state)).transpose()?.unwrap_or_default())?)
    }

    async fn open(&self, state: &Snapshot, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>) -> Result<topology::Topology, DeploymentError> {
        let clients = self.clients().await.into_iter().map(|(declared, networks)| Ok((declared, networks?))).collect::<Result<_, DeploymentError>>()?;
        self.native(clients, Some(state), rules)
    }

    fn machines(&self, state: &Snapshot) -> Result<BTreeMap<String, Machine>, DeploymentError> {
        let placed = self.environment.machines.iter().map(|machine| {
            let zone = machine.capacity.provider_scope().and_then(|scope| scope.location.zone()).map(str::to_owned);
            Ok(state.held(&(&machine.id).into())?.map(|held| (machine.id.name().to_string(), Machine { identity: held.identity, zone })))
        });
        placed.filter_map(Result::transpose).collect()
    }

    // --- [OBSERVATION]

    pub(crate) async fn observe(&self, state: Option<&Snapshot>, ingress: Option<&Ingress>, bound: NonZero<usize>) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        let (opened, unavailable): (Vec<_>, Vec<_>) = self.clients().await.into_iter().partition_map(|(declared, networks)| match networks {
            Ok(networks) => itertools::Either::Left((declared, networks)),
            Err(error) => itertools::Either::Right((declared.id.name().clone(), Err(error))),
        });
        let names = opened.iter().map(|(declared, _)| *declared).collect::<Vec<_>>();
        let native = self.native(opened, state, |network| internet_access::rules(self.environment, network, ingress))?;
        let observed = stream::iter(names).map(async |declared| (declared.id.name().clone(), self.observe_network(&native, declared, ingress).await)).buffer_unordered(bound.get());
        Ok(observed.chain(stream::iter(unavailable)).collect().await)
    }

    async fn observe_network(&self, native: &topology::Topology, declared: &Vpc, ingress: Option<&Ingress>) -> Result<Network, DeploymentError> {
        let name = declared.id.name().to_string();
        let keys = native.keys().into_iter().filter(|key| key.network == name);
        let observed = native.observe(keys).await?;
        let changes = native.changes(&name, &observed)?;
        let is_ready = changes.iter().all(|(key, _)| key.part != Part::Firewall);
        let firewall = observed.get(&ResourceKey { part: Part::Firewall, network: name });
        let internet_access = firewall.and_then(|found| InternetAccess::of(self.environment, declared, ingress, is_ready, found));
        Ok(Network { observed, changes, internet_access })
    }

    // --- [DECLARATIONS]

    pub(crate) fn unattachable(&self) -> impl Iterator<Item = (Address, DeploymentError)> {
        let memberships = grouped::<_, _, Vec<_>>(self.members().map(|(network, machine)| (machine.name(), [network])));
        let shared = memberships.into_iter().filter(|(_, networks)| networks.len() > 1);
        shared.map(|(machine, networks)| {
            let reason = format!("subnets of {} require multiple network interfaces", networks.into_iter().format(" and "));
            (Segment::Machine(machine.clone()).into(), unsupported_by(machine, reason))
        })
    }

    pub(crate) fn declared_parts(&self) -> Result<Vec<Declared<'deployment>>, serde_json::Error> {
        let peerings = self.peerings();
        let networks = self.provided().flat_map(|network| {
            let parent = Address::from(&network.id);
            let peers = peerings.iter().filter(|(left, right)| [left, right].contains(&network.id.name()));
            let peers = peers.filter_map(|(left, right)| self.declared(if left == network.id.name() { right } else { left })).flat_map(|peer| peer.blocks.iter().copied()).collect::<Vec<_>>();
            let whole = serde_json::to_value((&network.blocks, &network.provider, &network.origin)).map(|work| Declared { address: parent.clone(), origin: Some(&network.origin), work });
            let firewall = (network.origin == Origin::Create).then(|| Ok(Declared { address: parent.child(Segment::Ingress), origin: None, work: Value::Null }));
            let subnets = network.subnets.iter().flat_map(move |subnet| {
                let segment = parent.child(Segment::Subnet(subnet.cidr));
                let translated = subnet.nat.iter().flat_map(|_| zirbana::network::INTERNET);
                let destinations = subnet.routes.iter().map(|route| route.to).chain(peers.iter().copied()).chain(translated).collect::<BTreeSet<_>>();
                let table = serde_json::to_value(destinations).map(|work| Declared { address: segment.child(Segment::RouteTable), origin: None, work });
                let nat = subnet.nat.as_ref().map(|nat| serde_json::to_value(nat).map(|work| Declared { address: segment.child(Segment::Gateway), origin: Some(&nat.origin), work }));
                let held = serde_json::to_value((&subnet.location, &subnet.origin)).map(|work| Declared { address: segment, origin: Some(&subnet.origin), work });
                [held, table].into_iter().chain(nat)
            });
            iter::once(whole).chain(firewall).chain(subnets).collect::<Vec<_>>()
        });
        let peered = peerings.iter().map(|(local, peer)| Address::from(Segment::Network(local.clone())).child(Segment::Peering(peer.clone())));
        let forwarding = self.gateways().unique().map(|gateway| Address::from(Segment::Machine(gateway.clone())).child(Segment::Forwarding));
        networks.chain(peered.chain(forwarding).map(|address| Ok(Declared { address, origin: None, work: Value::Null }))).collect()
    }

    pub(crate) fn obsolete(&self, state: &Snapshot) -> Vec<Address> {
        let (peerings, gateways) = (self.peerings(), self.gateways().collect::<BTreeSet<_>>());
        let is_obsolete = |address: &Address| match address.segments() {
            [Segment::Network(local), Segment::Peering(peer)] => !peerings.contains(&(local.clone(), peer.clone())) && [local, peer].into_iter().all(|name| self.declared(name).is_some()),
            [Segment::Machine(machine), Segment::Forwarding] => !gateways.contains(machine) && self.members().any(|(_, member)| member.name() == machine),
            _ => false,
        };
        state.records.iter().filter(|(address, record)| !record.is_vacant() && is_obsolete(address)).map(|(address, _)| address.clone()).collect()
    }

    pub(crate) fn standing(&self, networks: &BTreeMap<Name, Network>, state: &Snapshot) -> Result<Vec<Address>, serde_json::Error> {
        let is_unchanged = |key: &ResourceKey| {
            let reviewed = Name::try_new(&*key.network).ok().and_then(|name| networks.get(&name));
            reviewed.is_some_and(|reviewed| (reviewed.observed.contains_key(key) || matches!(key.part, Part::RouteTable(_))) && reviewed.changes.iter().all(|(changed, _)| changed != key))
        };
        let admits = |access: &InternetAccess| access.ready && access.desired.iter().all(|rule| access.observed.admits(rule));
        let stands = |address: &Address| match (address.segments(), parts_of(address).as_slice()) {
            ([Segment::Network(network), Segment::Ingress], _) => networks.get(network).and_then(|reviewed| reviewed.internet_access.as_ref()).is_some_and(admits),
            (_, keys) => !keys.is_empty() && keys.iter().all(is_unchanged),
        };
        let is_settled = |address: &Address| state.record(address).is_some_and(|record| record.standing.is_some() && record.open().is_none());
        Ok(self.declared_parts()?.into_iter().map(|part| part.address).filter(|address| is_settled(address) && stands(address)).collect())
    }

    // --- [RECONCILIATION]

    fn group<'topology>(&self, native: &'topology topology::Topology, address: &Address, held: &Recorded, goal: Goal) -> Result<Group<'topology>, DeploymentError> {
        Group::new(native, self.keys(native, address), held, goal).ok_or_else(|| refused(address, "is no part of a declared provider network"))
    }

    pub(crate) async fn converge(&self, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        self.ensure(&self.open(state, rules).await?, step, state).await
    }

    pub(crate) fn attachments(&self, state: &Snapshot) -> Result<BTreeMap<Name, NetworkAttachment>, DeploymentError> {
        let gateways = self.gateways().collect::<BTreeSet<_>>();
        let subnets = self.provided().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
        let attached = subnets.map(|(network, subnet)| {
            let parent = Address::from(&network.id);
            let (Some(owner), Some(segment)) = (state.held(&parent)?, state.held(&parent.child(Segment::Subnet(subnet.cidr)))?) else { return Ok(Vec::new()) };
            let Some(provider) = state.output::<Provider>(&parent, PROVIDER)? else { return Ok(Vec::new()) };
            let members = subnet.machines.iter().map(|machine| {
                let attachment = NetworkAttachment { provider, network: owner.identity.id.clone(), subnet: segment.identity.id.clone(), ip_forwarding: gateways.contains(machine.name()) };
                (machine.name().clone(), attachment)
            });
            Ok(members.collect::<Vec<_>>())
        });
        attached.collect::<Result<Vec<_>, DeploymentError>>().map(|attached| attached.into_iter().flatten().collect())
    }

    pub(crate) async fn close(&self, network: &Name, ingress: Option<&Ingress>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let native = self.open(state, |opened| internet_access::rules(self.environment, opened, ingress)).await?;
        let observed = native.observe([ResourceKey { part: Part::Firewall, network: network.to_string() }]).await?;
        let keys = native.closings(network.as_ref(), &observed).collect::<Vec<_>>();
        let held = recorded(None, &Segment::Network(network.clone()).into(), step.request.id);
        if let Some(closing) = Group::new(&native, keys, &held, Goal::Absent) {
            step.remove(&closing as &dyn Supplier<Members>, &held).await?;
        }
        Ok(Outputs::default())
    }

    pub(crate) async fn forward(
        &self,
        machine: &Id<{ Kind::Machine }>,
        connection: Option<&zirbana_ssh::Client>,
        step: &mut Step<'_, Address, DeploymentError>,
        state: &Snapshot,
    ) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address.clone();
        let is_gateway = self.gateways().any(|gateway| gateway == machine.name());
        let forwarded = self.provided().find_map(|network| {
            let routes = network.subnets.iter().flat_map(|subnet| &subnet.routes).filter(|route| route.via == *machine);
            let settings = routes.map(|route| (forwarding_key(route.to), "1".to_owned())).collect::<BTreeMap<_, _>>();
            (!settings.is_empty()).then(|| (self.owner(network.id.name()).simple().to_string(), settings))
        });
        if let Some((connection, (owner, settings))) = connection.zip(forwarded) {
            let host = zirbana_machine::Machine::from(connection.clone());
            if !sysctl::matches(&host, &settings).await? {
                sysctl::reconcile(&host, &owner, &settings).await?;
            }
        }
        let native = self.open(state, |_| BTreeSet::new()).await?;
        if !is_gateway {
            return self.remove(&native, step, state).await;
        }
        let is_ours = state.held(&machine.into())?.is_some_and(|held| held.owner.is_some()) && self.environment.machines.iter().any(|held| held.id == *machine && held.origin == Origin::Create);
        let group = self.group(&native, address, &recorded(None, address, step.request.id), Goal::Stated)?;
        let is_reached = (&group as &dyn Supplier<Members>).read(Lookup::Id("")).await?.is_some_and(|found| found.observed.is_reached);
        (is_reached || is_ours).ok_or_else(|| unsupported_by(machine.name(), "the engine cannot change forwarding on a borrowed interface"))?;
        self.ensure(&native, step, state).await
    }

    async fn ensure(&self, native: &topology::Topology, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address.clone();
        if self.keys(native, address).is_empty() {
            return Ok(Outputs::default());
        }
        let origin = self.declared_parts()?.into_iter().find(|part| part.address == *address).and_then(|part| part.origin);
        let goal = if address.kind() == Kind::Gateway { Goal::Usable } else { Goal::Stated };
        let stated = origin.unwrap_or(&Origin::Create);
        let acquired = state.acquired(address, stated)?;
        let held = recorded(acquired.clone(), address, step.request.id);
        let group = self.group(native, address, &held, goal)?;
        let supplier: &dyn Supplier<Members> = &group;
        if matches!(stated, Origin::Existing(_)) {
            let found = supplier.read(Lookup::Id("")).await?.filter(|found| found.observed.is_reached);
            let found = found.ok_or_else(|| refused(address, "is not ready as declared, and `existing` never changes it. `adopt` takes it over"))?;
            return Ok(object(&Recorded { identity: found.identity, owner: None }, stated)?.with(PROVIDER, &group.provider())?);
        }
        let is_created = acquired.is_none()
            && origin == Some(&Origin::Create)
            && supplier.read(Lookup::Owner(step.request.id)).await?.is_none_or(|found| step.request.receipt.is_some() && !found.observed.is_default());
        let found = if is_created { step.create(supplier, ()).await? } else { step.change(supplier, &held, (), None).await? };
        let made = Recorded { identity: found.identity, ..held };
        let made = match goal {
            Goal::Usable => Recorded { identity: step.change(&self.group(native, address, &made, Goal::Stated)? as &dyn Supplier<Members>, &made, (), None).await?.identity, ..made },
            Goal::Stated | Goal::Absent => made,
        };
        let is_adopted = state.output(address, ADOPTED)?.unwrap_or_else(|| origin.is_some() && !is_created);
        Ok(object(&made, stated)?.with(PROVIDER, &group.provider())?.with(ADOPTED, &is_adopted)?)
    }

    // --- [REMOVAL]

    pub(crate) async fn find(&self, state: &Snapshot, address: &Address) -> Result<Option<String>, DeploymentError> {
        let native = self.open(state, |_| BTreeSet::new()).await?;
        let group = self.group(&native, address, &recorded(state.held(address)?, address, Uuid::nil()), Goal::Absent)?;
        let found = (&group as &dyn Supplier<Members>).read(Lookup::Id("")).await?;
        let is_same = found.as_ref().zip(state.held(address)?).is_none_or(|(found, held)| found.is(group.provider(), &held.identity));
        is_same.ok_or_else(|| refused(address, "has a different native identity from the recorded one"))?;
        Ok(found.map(|found| found.identity.id))
    }

    pub(crate) async fn others(&self, state: &Snapshot, address: &Address, name: &Name) -> Result<BTreeSet<String>, DeploymentError> {
        let Some(network) = state.held(address)? else { return Ok(BTreeSet::new()) };
        let known = state.records.keys().filter(|held| address.contains(held) || held.segments().first().is_some_and(|root| matches!(root, Segment::Network(_))));
        let known = known.map(|held| Ok(state.held(held)?.map(|held| held.identity.id))).collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let client = self.clients().await.into_iter().find(|(declared, _)| declared.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?.1?;
        let inside = client.contents(&network.identity.id).await?.into_iter().map(|found| found.identity.id);
        Ok(inside.filter(|id| !known.contains(&Some(id.clone()))).collect())
    }

    pub(crate) async fn retire(&self, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        self.remove(&self.open(state, |_| BTreeSet::new()).await?, step, state).await
    }

    async fn remove(&self, native: &topology::Topology, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address.clone();
        let held = recorded(state.held(address)?, address, step.request.id);
        step.remove(&self.group(native, address, &held, Goal::Absent)? as &dyn Supplier<Members>, &held).await?;
        Ok(Outputs::default())
    }

    // --- [ADDRESSES]

    fn subnet(&self, network: &Name, prefix: &IpNet) -> Option<&'deployment Subnet> { self.declared(network)?.subnets.iter().find(|subnet| subnet.cidr == *prefix) }

    pub(crate) fn is_member(&self, network: &Name, prefix: &IpNet, machine: &Name) -> bool {
        self.subnet(network, prefix).is_some_and(|subnet| subnet.machines.iter().any(|member| member.name() == machine))
    }

    pub(crate) fn routes_through(&self, network: &Name, prefix: &IpNet, machine: &Name) -> bool {
        self.subnet(network, prefix).is_some_and(|subnet| subnet.routes.iter().any(|route| route.via.name() == machine))
    }

    pub(crate) fn joins(&self, network: &Name, machine: &Name) -> bool { self.members().any(|(name, member)| name == network && member.name() == machine) }

    pub(crate) fn gateways(&self) -> impl Iterator<Item = &'deployment Name> + use<'deployment> {
        self.provided().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| route.via.name())
    }

    fn members(&self) -> impl Iterator<Item = (&'deployment Name, &'deployment Id<{ Kind::Machine }>)> + use<'deployment> {
        self.provided().flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(move |machine| (network.id.name(), machine)))
    }

    fn peerings(&self) -> BTreeSet<(Name, Name)> {
        self.provided().flat_map(|local| local.peers.iter().map(move |peer| (local.id.name().min(peer.name()).clone(), local.id.name().max(peer.name()).clone()))).collect()
    }

    fn keys(&self, native: &topology::Topology, address: &Address) -> Vec<ResourceKey> {
        let keys = match address.segments() {
            [Segment::Machine(machine), Segment::Forwarding] => {
                let networks = self.members().filter(|(_, member)| member.name() == machine).map(|(network, _)| network);
                networks.map(|network| ResourceKey { part: Part::IpForwarding(machine.to_string()), network: network.to_string() }).collect()
            }
            [Segment::Network(network), Segment::Ingress] =>
                native.keys().into_iter().filter(|held| held.network == network.as_ref() && matches!(held.part, Part::Firewall | Part::Ingress(_))).collect(),
            [.., Segment::RouteTable] => parts_of(address).into_iter().filter(|table| native.keys().contains(table)).collect(),
            _ => parts_of(address),
        };
        keys.into_iter().filter(|held| native.provider(&held.network).is_some()).collect()
    }
}

fn recorded(held: Option<Recorded>, address: &Address, request: Uuid) -> Recorded {
    let held = held.unwrap_or_else(|| Recorded { identity: Identity { id: address.to_string(), immutable: address.to_string() }, owner: None });
    Recorded { owner: held.owner.or(Some(request)), ..held }
}

fn parts_of(address: &Address) -> Vec<ResourceKey> {
    let key = |network: &Name, part| ResourceKey { part, network: network.to_string() };
    match address.segments() {
        [Segment::Network(network)] => vec![key(network, Part::Network)],
        [Segment::Network(network), Segment::Subnet(cidr)] => vec![key(network, Part::Subnet(*cidr))],
        [Segment::Network(network), Segment::Subnet(cidr), Segment::Gateway] => vec![key(network, Part::NatGateway(*cidr))],
        [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable] => vec![key(network, Part::RouteTable(*cidr))],
        [Segment::Network(network), Segment::Peering(peer)] => vec![key(peer, Part::Peering(network.to_string())), key(network, Part::Peering(peer.to_string()))],
        _ => Vec::new(),
    }
}

fn source(origin: &Origin) -> Source {
    match origin {
        Origin::Create => Source::Create,
        Origin::Existing(id) => Source::Read(id.clone()),
        Origin::Adopt(id) => Source::Adopt(id.clone()),
    }
}
