use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Retirement;
use zirbana::names::Name;
use zirbana::network::{INTERNET, Subnet, Vpc, overlap};
use zirbana::reference::{Address, Adoption, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Lookup, Provider, Recorded, Supplier, is_same};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_virtual_networks::Networks;
use zirbana_virtual_networks::group::{Goal, Group, Members};
use zirbana_virtual_networks::resources::{IngressRule, Machine, Occupant};
use zirbana_virtual_networks::topology::{self, NatSpec, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};

use self::internet_access::InternetAccess;
use crate::accounts::Accounts;
use crate::accounts::compute::provider;
use crate::accounts::providers::Place;
use crate::retirement::resources::consumer;
use crate::state::{DEFAULT, Snapshot, object};
use crate::storage::refused;
use crate::suppliers::{Identities, unsupported_by};
use crate::{DeploymentError, ownership};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connectivity;
pub mod internet_access;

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

    async fn clients(&self, state: Option<&Snapshot>) -> Vec<(&'deployment Vpc, Result<Arc<dyn Networks>, DeploymentError>)> {
        let opened = async |declared: &Vpc, provider| {
            let networks = self.accounts.networks(provider, declared.id.name()).await?;
            if let Some(held) = state.map(|state| state.held(&(&declared.id).into())).transpose()?.flatten() {
                networks.verify_account(&held.identity.id, held.account.as_deref()).await?;
            }
            Ok::<_, DeploymentError>(networks)
        };
        let clients = self.environment.networks.iter().map(async |declared| match &declared.provider {
            Some(provider) => Some((declared, opened(declared, provider).await)),
            None => declared.subnets.iter().any(|subnet| !subnet.routes.is_empty()).then(|| (declared, Err(unsupported_by(declared.id.name(), "subnet-scoped routes need a provider")))),
        });
        join_all(clients).await.into_iter().flatten().collect()
    }

    fn native(
        &self,
        clients: Vec<(&'deployment Vpc, Arc<dyn Networks>)>,
        identities: Option<Identities<'_>>,
        rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>,
    ) -> Result<topology::Topology, DeploymentError> {
        let ids = clients.iter().map(|(declared, _)| &declared.id).collect::<BTreeSet<_>>();
        let source = |address: &Address, stated: &Origin| identities.map_or_else(|| Ok(stated.clone()), |identities| identities.state.origin(address, stated)).map(source_of);
        let specs = clients.iter().map(|(declared, networks)| {
            let is_unrouted = |destination: &IpNet, has_gateway: bool| has_gateway && *destination == INTERNET[0] && !networks.routes_nat_gateways();
            let subnets = declared.subnets.iter().map(|subnet| {
                let routes = subnet.routes.iter().map(|route| (route.to, Some(route.via.name().to_string())));
                let address = Address::from(&declared.id).child(Segment::Subnet(subnet.cidr));
                let [table, gateway] = [Segment::RouteTable, Segment::Gateway].map(|part| address.child(part));
                let stated = self.destinations(declared, subnet).into_iter().filter(|destination| !is_unrouted(destination, subnet.nat.is_some())).collect::<BTreeSet<_>>();
                let recorded = identities.and_then(|identities| identities.state.record(&table)).into_iter().flat_map(Record::requests).map(|request| {
                    let is_translated = request.dependencies.contains(&gateway);
                    Ok::<_, DeploymentError>(destinations_of(request)?.into_iter().filter(move |destination| !is_unrouted(destination, is_translated)))
                });
                let recorded = recorded.flatten_ok().collect::<Result<BTreeSet<_>, _>>()?;
                let withdrawn = (&recorded - &stated).into_iter().map(|destination| (destination, None));
                let nat = subnet.nat.as_ref().map(|nat| {
                    let source = source(&gateway, &nat.origin)?;
                    Ok::<_, DeploymentError>(NatSpec { source, uplink: nat.uplink, size: nat.size, addresses: nat.addresses.iter().copied().collect(), ..NatSpec::default() })
                });
                let spec = SubnetSpec {
                    source: source(&address, &subnet.origin)?,
                    location: subnet.location.as_ref().map(ToString::to_string),
                    ipv6: subnet.ipv6,
                    machines: subnet.machines.iter().map(|machine| machine.name().to_string()).collect(),
                    routes: withdrawn.chain(routes).collect(),
                    nat: nat.transpose()?,
                };
                Ok((subnet.cidr, spec))
            });
            let spec = NetworkSpec {
                owner: self.owner(declared.id.name()),
                source: source(&(&declared.id).into(), &declared.origin)?,
                prefixes: declared.blocks.iter().copied().collect(),
                ipv6: declared.ipv6,
                subnets: subnets.collect::<Result<_, DeploymentError>>()?,
                peers: declared.peers.iter().filter(|peer| ids.contains(peer)).map(|peer| peer.name().to_string()).collect(),
                ingress: (declared.origin == Origin::Create).then(|| rules(declared)),
            };
            Ok(spec)
        });
        let specs = specs.collect::<Result<Vec<_>, DeploymentError>>()?;
        let networks = iter::zip(clients, specs).map(|((declared, networks), spec)| (declared.id.name().to_string(), networks, spec));
        let machines = identities.map(|identities| self.machines(identities)).transpose()?.unwrap_or_default();
        Ok(topology::Topology::new(networks, machines)?)
    }

    async fn open(&self, identities: Identities<'_>, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>) -> Result<topology::Topology, DeploymentError> {
        let clients = self.clients(Some(identities.state)).await.into_iter().map(|(declared, networks)| Ok((declared, networks?))).collect::<Result<_, DeploymentError>>()?;
        self.native(clients, Some(identities), rules)
    }

    fn machines(&self, identities: Identities<'_>) -> Result<BTreeMap<String, Machine>, DeploymentError> {
        let placed = self.environment.machines.iter().map(|machine| {
            let zone = machine.capacity.provider_scope().and_then(|scope| scope.location.zone()).map(str::to_owned);
            Ok(identities.held(&(&machine.id).into())?.map(|held| (machine.id.name().to_string(), Machine { identity: held.identity, zone })))
        });
        placed.filter_map(Result::transpose).collect()
    }

    // --- [OBSERVATION]

    pub(crate) async fn observe(&self, state: Option<&Snapshot>, ingress: Option<&Ingress>, bound: NonZero<usize>) -> Result<BTreeMap<Name, Result<Network, DeploymentError>>, DeploymentError> {
        let (opened, unavailable): (Vec<_>, Vec<_>) = self.clients(state).await.into_iter().partition_map(|(declared, networks)| match networks {
            Ok(networks) => itertools::Either::Left((declared, networks)),
            Err(error) => itertools::Either::Right((declared.id.name().clone(), Err(error))),
        });
        let names = opened.iter().map(|(declared, _)| *declared).collect::<Vec<_>>();
        let native = self.native(opened, state.map(Identities::from), |network| internet_access::rules(self.environment, network, ingress))?;
        let observed = stream::iter(names).map(async |declared| (declared.id.name().clone(), self.observe_network(&native, declared, state).await)).buffer_unordered(bound.get());
        Ok(observed.chain(stream::iter(unavailable)).collect().await)
    }

    async fn observe_network(&self, native: &topology::Topology, declared: &Vpc, state: Option<&Snapshot>) -> Result<Network, DeploymentError> {
        let replaced = OptionFuture::from(state.map(|state| self.replaced(state, declared.id.name()))).await.transpose()?.unwrap_or_default();
        let name = declared.id.name().to_string();
        let keys = native.keys().into_iter().filter(|key| key.network == name);
        let observed = native.observe(keys).await?;
        let leaving = replaced.iter().flat_map(parts_of).map(|key| (key, Action::Remove));
        let changes = native.changes(&name, &observed)?.into_iter().chain(leaving).collect::<Vec<_>>();
        let is_ready = changes.iter().all(|(key, _)| key.part != Part::Firewall);
        let firewall = observed.get(&ResourceKey { part: Part::Firewall, network: name.clone() });
        let internet_access = firewall.and_then(|found| InternetAccess::of(self.environment, declared, native.ingress(&name).unwrap_or_default(), is_ready, found));
        Ok(Network { observed, changes, internet_access })
    }

    async fn replaced(&self, state: &Snapshot, network: &Name) -> Result<BTreeSet<Address>, DeploymentError> {
        let is_inside = |address: &Address| matches!(address.segments(), [Segment::Network(parent), Segment::Subnet(_), ..] if parent == network);
        let leaving = self.obsolete(state).into_iter().filter(is_inside).collect::<BTreeSet<_>>();
        let is_unfinished = |record: &Record<Address>| record.standing.is_none() || record.open().is_some_and(|open| open.action != Action::Remove);
        for address in &leaving {
            let reason = match address.segments() {
                _ if let Some(held) = state.protection(address) => Some(format!("{held} is protected")),
                _ if state.record(address).is_some_and(is_unfinished) => Some("a request for it is unfinished".to_owned()),
                _ if state.is_borrowed(address) || state.is_adopted(address)? => Some("this environment did not create it".to_owned()),
                _ if state.is_default(address)? => Some("the default subnet belongs to its network".to_owned()),
                _ if let Some(consumer) = consumer(state, address, &leaving) => Some(format!("{consumer} needs it")),
                [_, Segment::Subnet(_)] => {
                    let staying = self.occupants(state, address, network, &[]).await?;
                    (!staying.is_empty()).then(|| format!("it holds {}", staying.iter().join(", ")))
                }
                _ => None,
            };
            reason.map_or(Ok(()), |reason| Err(refused(address, format!("has to leave first, as a new subnet takes over its range, and {reason}"))))?;
        }
        Ok(leaving)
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
            let whole = serde_json::to_value((&network.blocks, network.ipv6, &network.provider, &network.origin)).map(|work| Declared { address: parent.clone(), origin: Some(&network.origin), work });
            let firewall = (network.origin == Origin::Create).then(|| Ok(Declared { address: parent.child(Segment::Ingress), origin: None, work: Value::Null }));
            let subnets = network.subnets.iter().flat_map(move |subnet| {
                let segment = parent.child(Segment::Subnet(subnet.cidr));
                let table = serde_json::to_value(self.destinations(network, subnet)).map(|work| Declared { address: segment.child(Segment::RouteTable), origin: None, work });
                let nat = subnet.nat.as_ref().map(|nat| serde_json::to_value(nat).map(|work| Declared { address: segment.child(Segment::Gateway), origin: Some(&nat.origin), work }));
                let held = serde_json::to_value((&subnet.location, subnet.ipv6, &subnet.origin)).map(|work| Declared { address: segment, origin: Some(&subnet.origin), work });
                [held, table].into_iter().chain(nat)
            });
            iter::once(whole).chain(firewall).chain(subnets).collect::<Vec<_>>()
        });
        let peered = peerings.iter().map(|(local, peer)| Address::from(Segment::Network(local.clone())).child(Segment::Peering(peer.clone())));
        let forwarding = self.gateways().unique().map(|gateway| Address::from(Segment::Machine(gateway.clone())).child(Segment::Forwarding));
        networks.chain(peered.chain(forwarding).map(|address| Ok(Declared { address, origin: None, work: Value::Null }))).collect()
    }

    pub(crate) fn obsolete(&self, state: &Snapshot) -> Vec<Address> {
        let peerings = self.peerings();
        let is_obsolete = |address: &Address, record: &Record<Address>| match address.segments() {
            [Segment::Network(local), Segment::Peering(peer)] => !peerings.contains(&(local.clone(), peer.clone())) && [local, peer].into_iter().all(|name| self.declared(name).is_some()),
            [Segment::Machine(machine), Segment::Forwarding] =>
                self.gateways().all(|gateway| gateway != machine) && self.members().any(|(_, member)| member.name() == machine) && self.left_behind(state, address).next().is_none(),
            [Segment::Network(network), Segment::Subnet(cidr), ..] => self.is_replaced(network, cidr) && record.live().any(|request| request.work != json!([])),
            _ => false,
        };
        state.records.iter().filter(|(address, record)| !record.is_vacant() && is_obsolete(address, record)).map(|(address, _)| address.clone()).collect()
    }

    fn is_replaced(&self, network: &Name, prefix: &IpNet) -> bool {
        self.subnet(network, prefix).is_none() && self.declared(network).is_some_and(|network| network.subnets.iter().any(|held| overlap(&held.cidr, prefix)))
    }

    fn left_behind<'state>(&self, state: &'state Snapshot, forwarding: &Address) -> impl Iterator<Item = &'state Request<Address>> {
        let is_left = move |address: &Address| matches!(address.segments(), [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable] if self.subnet(network, cidr).is_none());
        state.records.iter().filter(move |(address, _)| is_left(address)).flat_map(|(_, record)| record.live()).filter(move |request| request.dependencies.contains(forwarding))
    }

    pub(crate) fn standing(&self, networks: &BTreeMap<Name, Network>, state: &Snapshot) -> Result<Vec<Address>, serde_json::Error> {
        let is_unchanged = |key: &ResourceKey| {
            let reviewed = Name::try_new(&*key.network).ok().and_then(|name| networks.get(&name));
            reviewed.is_some_and(|found| (found.observed.contains_key(key) || matches!(key.part, Part::RouteTable(_))) && found.changes.iter().all(|(changed, _)| changed != key))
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

    fn group<'topology>(&self, native: &'topology topology::Topology, address: &Address, goal: Goal) -> Result<Group<'topology>, DeploymentError> {
        Group::new(native, self.keys(native, address), goal).ok_or_else(|| refused(address, "is no part of a declared provider network"))
    }

    pub(crate) async fn converge(&self, rules: impl Fn(&Vpc) -> BTreeSet<IngressRule>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        self.ensure(&self.open(Identities::of(state, step), rules).await?, step, state).await
    }

    pub(crate) fn attachment(&self, machine: &Id<{ Kind::Machine }>, identities: Identities<'_>) -> Result<Option<NetworkAttachment>, DeploymentError> {
        let joined = self.environment.subnets_for(machine).find_map(|(network, subnet)| Some((network, subnet, Place::from(network.provider.as_ref()?).provider())));
        let attached = joined.map(|(network, subnet, provider)| {
            let address = Address::from(&network.id);
            let ends = [address.child(Segment::Subnet(subnet.cidr)), address];
            let [segment, whole] = ends.try_map(|end| identities.held(&end)?.ok_or_else(|| refused(&end, format!("has no native identity that {machine} could join"))))?;
            let ip_forwarding = self.gateways().any(|gateway| gateway == machine.name());
            Ok(NetworkAttachment { provider, network: whole.identity.id, subnet: segment.identity.id, ip_forwarding })
        });
        attached.transpose()
    }

    pub(crate) async fn close(&self, network: &Name, ingress: Option<&Ingress>, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let native = self.open(Identities::of(state, step), |opened| internet_access::rules(self.environment, opened, ingress)).await?;
        if let Some(closing) = Group::new(&native, [ResourceKey { part: Part::Ingress, network: network.to_string() }], Goal::Stated) {
            step.change(&closing as &dyn Supplier<Members>, &closing.recorded(None, step.request.id), (), None).await?;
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
        let address = &step.change.address;
        let stated = |network: &'deployment Vpc| network.subnets.iter().flat_map(|subnet| &subnet.routes).filter(move |route| route.via == *machine).map(|route| route.to);
        let led = self.provided().find(|network| stated(network).next().is_some());
        if let Some((connection, network)) = connection.zip(led) {
            let left = self.left_behind(state, address).map(destinations_of).flatten_ok().collect::<Result<Vec<_>, _>>()?;
            let settings = stated(network).chain(left).map(|to| (forwarding_key(to), "1".to_owned())).collect();
            let host = zirbana_machine::Machine::from(connection.clone());
            sysctl::reconcile(&host, &self.owner(network.id.name()).simple().to_string(), &settings).await?;
        }
        let identities = Identities::of(state, step);
        let is_ours = identities.held(&machine.into())?.is_some_and(|held| held.owner.is_some()) && self.environment.machines.iter().any(|held| held.id == *machine && held.origin == Origin::Create);
        let native = self.open(identities, |_| BTreeSet::new()).await?;
        if led.is_none() {
            return self.remove(&native, step, state).await;
        }
        let group = self.group(&native, address, Goal::Stated)?;
        let is_reached = (&group as &dyn Supplier<Members>).read(Lookup::Id("")).await?.is_some_and(|found| found.ready);
        (is_reached || is_ours).ok_or_else(|| unsupported_by(machine.name(), "the engine cannot change forwarding on a borrowed interface"))?;
        self.ensure(&native, step, state).await
    }

    async fn ensure(&self, native: &topology::Topology, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        if matches!(address.segments(), [.., Segment::RouteTable | Segment::Ingress]) && self.keys(native, address).is_empty() {
            return Ok(Outputs::default());
        }
        let origin = self.declared_parts()?.into_iter().find(|part| part.address == *address).and_then(|part| part.origin);
        let (stated, request) = (origin.unwrap_or(&Origin::Create), step.request.id);
        let acquired = state.acquired(address, stated)?;
        let is_new = acquired.is_none() && origin == Some(&Origin::Create);
        let group = self.group(native, address, Goal::Stated)?;
        let supplier: &dyn Supplier<Members> = &group;
        let looking = origin.filter(|_| acquired.is_none()).map(|_| supplier.read(if is_new { Lookup::Owner(request) } else { Lookup::Id("") }));
        let found = OptionFuture::from(looking).await.transpose()?.flatten().map(|found| (found.identity, found.observed.is_default()));
        let found = found.filter(|(_, is_default)| !is_new || step.request.receipt.is_none() || *is_default);
        let is_default = match &found {
            _ if *stated != Origin::Create => false,
            Some((_, is_default)) => *is_default,
            None => state.is_default(address)?,
        };
        let acquisition = if let Some((identity, false)) = found.as_ref().filter(|_| is_new) { &Origin::Adopt(Adoption { id: identity.id.clone(), .. }) } else { stated };
        let native_identity = match found {
            Some((identity, _)) => Some(identity),
            None if is_new => Some(step.create(&self.group(native, address, Goal::Usable)? as &dyn Supplier<Members>, ()).await?.identity),
            None => None,
        };
        let held = group.recorded(native_identity.map(|identity| Recorded { identity, owner: None, account: None }).or(acquired), request);
        let settled = step.change(supplier, &held, (), None).await?;
        let made = supplier.record(settled.identity, held.owner.filter(|_| !matches!(stated, Origin::Existing(_)))).await?;
        Ok(object(step, &made, acquisition)?.with(DEFAULT, &is_default)?)
    }

    // --- [REMOVAL]

    pub(crate) async fn find(&self, state: &Snapshot, address: &Address) -> Result<Option<String>, DeploymentError> {
        let (native, held) = (self.open(state.into(), |_| BTreeSet::new()).await?, state.removable(address)?);
        let group = self.group(&native, address, Goal::Absent)?;
        let supplier = &group as &dyn Supplier<Members>;
        let found = match held {
            Some(held) => supplier.recorded(&Recorded { owner: None, ..held }).await?,
            None => supplier.read(Lookup::Id("")).await?,
        };
        Ok(found.map(|found| found.identity.id))
    }

    async fn client(&self, state: &Snapshot, address: &Address, name: &Name) -> Result<Arc<dyn Networks>, DeploymentError> {
        self.clients(Some(state)).await.into_iter().find(|(declared, _)| declared.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?.1
    }

    pub(crate) async fn occupants(&self, state: &Snapshot, address: &Address, name: &Name, retiring: &[Retirement]) -> Result<BTreeSet<String>, DeploymentError> {
        let Some((outer, subnet)) = state.held(&Segment::Network(name.clone()).into())?.zip(state.held(address)?) else { return Ok(BTreeSet::new()) };
        let client = self.client(state, address, name).await?;
        strangers(client.occupants(&outer.identity.id, &subnet.identity.id).await?, client.provider(), state, name, retiring)
    }

    pub(crate) async fn others(&self, state: &Snapshot, address: &Address, name: &Name, retiring: &[Retirement]) -> Result<BTreeSet<String>, DeploymentError> {
        let Some(network) = state.held(address)? else { return Ok(BTreeSet::new()) };
        let known = state.records.keys().filter(|held| matches!(held.segments(), [Segment::Network(_), ..]));
        let known = known.map(|held| Ok(state.held(held)?.map(|held| held.identity.id))).collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let peerings = state.standing().filter(|held| held.kind() == Kind::Peering).flat_map(parts_of);
        let peerings = self.open(state.into(), |_| BTreeSet::new()).await?.observe(peerings).await?;
        let known = known.into_iter().chain(peerings.values().map(|found| Some(found.identity.id.clone()))).collect::<BTreeSet<_>>();
        let (client, id) = (self.client(state, address, name).await?, &network.identity.id);
        let (inside, occupants) = join(client.contents(id), client.default_occupants(id)).await;
        let inside = inside?.into_iter().map(|found| found.identity.id).filter(|held| !known.contains(&Some(held.clone())));
        Ok(inside.chain(strangers(occupants?, client.provider(), state, name, retiring)?).collect())
    }

    pub(crate) async fn retire(&self, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let recorded = state.declaration(self.environment);
        let networks = recorded.networks.into_iter().filter(|network| self.declared(network.id.name()).is_some()).collect();
        let earlier = Topology { environment: &Environment { networks, ..recorded }, ..*self };
        earlier.remove(&earlier.open(Identities::of(state, step), |_| BTreeSet::new()).await?, step, state).await
    }

    async fn remove(&self, native: &topology::Topology, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        if address.kind() == Kind::RouteTable && self.keys(native, address).is_empty() {
            return Ok(Outputs::default());
        }
        let group = self.group(native, address, Goal::Absent)?;
        step.remove(&group as &dyn Supplier<Members>, &group.recorded(state.removable(address)?, step.request.id)).await?;
        Ok(Outputs::default())
    }

    // --- [ADDRESSES]

    fn subnet(&self, network: &Name, prefix: &IpNet) -> Option<&'deployment Subnet> { self.declared(network)?.subnets.iter().find(|subnet| subnet.cidr == *prefix) }

    pub(crate) fn uplink(&self, network: &Name, prefix: &IpNet) -> Option<IpNet> { self.subnet(network, prefix)?.nat.as_ref()?.uplink }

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

    fn destinations(&self, network: &Vpc, subnet: &Subnet) -> BTreeSet<IpNet> {
        let peers = self.provided().filter(|peer| peer.peers.contains(&network.id) || network.peers.contains(&peer.id)).flat_map(|peer| &peer.subnets);
        let peered = peers.filter(|far| !(far.machines.is_empty() || subnet.machines.is_empty())).map(|far| far.cidr);
        subnet.routes.iter().map(|route| route.to).chain(peered).chain(subnet.nat.iter().map(|_| INTERNET[0])).collect()
    }

    fn keys(&self, native: &topology::Topology, address: &Address) -> Vec<ResourceKey> {
        let keys = match address.segments() {
            [Segment::Machine(machine), Segment::Forwarding] => {
                let networks = self.members().filter(|(_, member)| member.name() == machine).map(|(network, _)| network);
                networks.map(|network| ResourceKey { part: Part::IpForwarding(machine.to_string()), network: network.to_string() }).collect()
            }
            [Segment::Network(network), Segment::Ingress] => vec![ResourceKey { part: Part::Firewall, network: network.to_string() }],
            _ => parts_of(address).into_iter().filter(|held| matches!(held.part, Part::Network | Part::Peering(_)) || native.keys().contains(held)).collect(),
        };
        keys.into_iter().filter(|held| native.provider(&held.network).is_some()).collect()
    }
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

fn destinations_of(table: &Request<Address>) -> Result<BTreeSet<IpNet>, DeploymentError> { Ok(serde_path_to_error::deserialize(&table.work)?) }

fn strangers(occupants: Vec<Occupant>, supplier: Provider, state: &Snapshot, name: &Name, retiring: &[Retirement]) -> Result<BTreeSet<String>, DeploymentError> {
    let recorded = |addresses: Vec<Address>| addresses.iter().filter_map(|held| state.held(held).transpose()).collect::<Result<Vec<_>, DeploymentError>>();
    let machines = recorded(retiring.iter().filter(|request| provider(&request.capacity) == Some(supplier)).map(|request| (&request.machine).into()).collect())?;
    let gateways = recorded(state.standing().filter(|held| matches!(held.segments(), [Segment::Network(parent), _, Segment::Gateway] if parent == name)).cloned().collect())?;
    let leaves = |occupant: &Occupant| match occupant {
        Occupant::Machine(found) => machines.iter().any(|held| is_same(supplier, &held.identity.immutable, &found.immutable)),
        Occupant::NatGateway(id) => gateways.iter().any(|held| held.identity.id == *id),
        Occupant::Other(_) => false,
    };
    Ok(occupants.into_iter().filter(|occupant| !leaves(occupant)).map(|occupant| occupant.to_string()).collect())
}

fn source_of(origin: Origin) -> Source {
    match origin {
        Origin::Create => Source::Create,
        Origin::Existing(id) => Source::Read(id),
        Origin::Adopt(Adoption { id, .. }) => Source::Adopt(id),
    }
}
