use core::iter;
use core::mem::discriminant;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use derive_more::{Deref, DerefMut};
use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Standing, Submission, Supplier};

use crate::networks::Networks;
use crate::resources::{
    Connection, Firewall, Forwarder, IngressRule, IpForwarding, Machine, NatGateway, Network, NextHop, Peering, Perimeter, Resource, RouteTable, Routing, Segment, Subnet, TimeoutSeconds, Translation,
};

// --- [VALUES] --------------------------------------------------------------------------

const MISMATCH: Refusal = Refusal::Invalid("it is of another kind");

const INTERNET: IpNet = IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    #[default]
    Create,
    Read(String),
    Adopt(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSpec {
    pub owner: Uuid,
    #[serde(default)]
    pub source: Source,
    pub prefixes: BTreeSet<IpNet>,
    #[serde(default)]
    pub subnets: BTreeMap<IpNet, SubnetSpec>,
    #[serde(default)]
    pub peers: BTreeSet<String>,
    #[serde(default)]
    pub ingress: Option<BTreeSet<IngressRule>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubnetSpec {
    pub source: Source,
    pub location: Option<String>,
    pub machines: BTreeSet<String>,
    pub routes: BTreeMap<IpNet, Option<String>>,
    pub nat: Option<NatSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NatSpec {
    pub source: Source,
    pub uplink: Option<IpNet>,
    pub size: Option<NonZero<u64>>,
    pub addresses: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

// --- [RESOURCES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{part} of {network}")]
pub struct ResourceKey {
    pub part: Part,
    pub network: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    #[display("network")]
    Network,
    #[display("subnet {_0}")]
    Subnet(IpNet),
    #[display("firewall")]
    Firewall,
    #[display("ingress of {_0}")]
    Ingress(IngressRule),
    #[display("NAT gateway for {_0}")]
    NatGateway(IpNet),
    #[display("peering with {_0}")]
    Peering(String),
    #[display("IP forwarding on {_0}")]
    IpForwarding(String),
    #[display("route table for {_0}")]
    RouteTable(IpNet),
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Deref, DerefMut)]
#[serde(transparent)]
pub struct Observed(#[serde_as(as = "Vec<(_, _)>")] BTreeMap<ResourceKey, Observation<Resource>>);

impl FromIterator<(ResourceKey, Observation<Resource>)> for Observed {
    fn from_iter<Found: IntoIterator<Item = (ResourceKey, Observation<Resource>)>>(found: Found) -> Self { Self(found.into_iter().collect()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Action {
    Create,
    Adopt,
    Update,
    Delete,
}

#[derive(Debug, Clone)]
pub struct Topology {
    networks: BTreeMap<String, (Arc<dyn Networks>, NetworkSpec)>,
    machines: BTreeMap<String, Machine>,
}

// --- [STEPS]

struct Wanted<'topology> {
    owner: Uuid,
    is_known: bool,
    steps: Box<dyn Steps + 'topology>,
}

#[async_trait]
trait Steps: Send + Sync {
    fn provider(&self) -> Provider;

    fn marks(&self) -> bool;

    async fn read(&self, source: &Source, owner: Uuid) -> Result<Option<Observation<Resource>>, ProviderError>;

    fn compare(&self, found: &Observation<Resource>) -> Standing;

    fn removal(&self, found: &Observation<Resource>) -> Standing;

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, owner: Uuid, request: Uuid) -> Result<Submission, ProviderError>;
}

struct Declared<'topology, T, Wanted> {
    supplier: &'topology dyn Supplier<T>,
    wanted: Wanted,
}

impl<T: TryFrom<Resource>, Wanted> Declared<'_, T, Wanted> {
    fn typed(found: &Observation<Resource>) -> Option<Observation<T>> { T::try_from(found.observed.clone()).ok().map(|observed| found.clone().map(|_| observed)) }
}

#[async_trait]
impl<'topology, T, Wanted> Steps for Declared<'topology, T, Wanted>
where
    T: zirbana_accounts::Resource<Request<'topology> = Wanted, Change<'topology> = Wanted> + TryFrom<Resource>,
    Wanted: Clone + Send + Sync,
    Resource: From<T>,
{
    fn provider(&self) -> Provider { self.supplier.provider() }

    fn marks(&self) -> bool { self.supplier.marks() }

    async fn read(&self, source: &Source, owner: Uuid) -> Result<Option<Observation<Resource>>, ProviderError> {
        let found = match source {
            Source::Create => self.supplier.recover(&self.wanted, owner).await?,
            Source::Read(id) | Source::Adopt(id) => self.supplier.find(Lookup::Id(id)).await?,
        };
        Ok(found.map(|found| found.map(Resource::from)))
    }

    fn compare(&self, found: &Observation<Resource>) -> Standing { Self::typed(found).map_or(Standing::Refused(MISMATCH), |found| T::compare(&found, &self.wanted, self.provider())) }

    fn removal(&self, found: &Observation<Resource>) -> Standing { Self::typed(found).map_or(Standing::Refused(MISMATCH), |found| T::removal(&found)) }

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, owner: Uuid, request: Uuid) -> Result<Submission, ProviderError> {
        let Some(found) = found.filter(|_| action != Action::Create) else { return self.supplier.create(self.wanted.clone(), owner).await };
        let native = Self::typed(found).ok_or_else(|| self.provider().refuse(&found.identity.id, MISMATCH))?;
        let operation = match action {
            Action::Adopt => self.supplier.mark(&native, owner).await?,
            Action::Create | Action::Update => self.supplier.apply(&native, &self.wanted, request).await?,
            Action::Delete => self.supplier.delete(&native, request).await?,
        };
        Ok(Submission::new(&found.identity.id, operation))
    }
}

struct Admission<'topology> {
    supplier: &'topology dyn Supplier<Firewall>,
    firewall: Observation<Firewall>,
    rule: IngressRule,
}

#[async_trait]
impl Steps for Admission<'_> {
    fn provider(&self) -> Provider { self.supplier.provider() }

    fn marks(&self) -> bool { false }

    async fn read(&self, _: &Source, _: Uuid) -> Result<Option<Observation<Resource>>, ProviderError> {
        let Observation { identity, ready, observed, .. } = &self.firewall;
        let owner = self.firewall.owner.clone().filter(|_| observed.ingress.contains(&self.rule));
        let is_admitted = owner.is_some() || observed.unmanaged.iter().any(|held| held.covers(&self.rule));
        Ok(is_admitted.then(|| Observation::new(&identity.id, &identity.immutable, owner, *ready, self.rule.into())))
    }

    fn compare(&self, found: &Observation<Resource>) -> Standing { if found.ready { Standing::Settled } else { Standing::Underway } }

    fn removal(&self, _: &Observation<Resource>) -> Standing { Standing::Differs }

    async fn send(&self, action: Action, _: Option<&Observation<Resource>>, _: Uuid, request: Uuid) -> Result<Submission, ProviderError> {
        let (id, rules) = (&self.firewall.identity.id, BTreeSet::from([self.rule]));
        let change = if action == Action::Delete { Perimeter { network: id, close: rules, ..Perimeter::default() } } else { Perimeter { network: id, open: rules, ..Perimeter::default() } };
        Ok(Submission::new(id, self.supplier.apply(&self.firewall, &change, request).await?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology {
    pub fn new(networks: impl IntoIterator<Item = (String, Arc<dyn Networks>, NetworkSpec)>, machines: BTreeMap<String, Machine>) -> Result<Self, ProviderError> {
        let topology = Self { networks: networks.into_iter().map(|(name, networks, spec)| (name, (networks, spec))).collect(), machines };
        for (name, (place, spec)) in &topology.networks {
            let refused = |part: Part, refusal: Refusal| place.provider().refuse(format_args!("{part} of {name}"), refusal);
            if spec.source == Source::Create {
                place.check(spec)?;
            }
            if let Some((prefix, _)) = spec.subnets.iter().find(|(_, subnet)| subnet.nat.is_some() && place.nat_gateways().is_none()) {
                return Err(refused(Part::NatGateway(*prefix), Refusal::Unsupported("NAT gateways are created at DigitalOcean alone")));
            }
            for peer in &spec.peers {
                let peers = topology.networks.get(peer).is_some_and(|(remote, _)| peer != name && remote.provider() == place.provider());
                peers.ok_or_else(|| refused(Part::Peering(peer.clone()), Refusal::Invalid("a peering connects two networks of the topology at one provider")))?;
            }
            for prefix in spec.subnets.keys() {
                let is_distinct = topology.routes(name, *prefix).map(|(destination, _)| destination).all_unique();
                is_distinct.ok_or_else(|| refused(Part::RouteTable(*prefix), Refusal::Invalid("two routes have one destination")))?;
            }
            for machine in spec.subnets.values().flat_map(|subnet| subnet.routes.values().flatten()) {
                topology.home(name, machine).ok_or_else(|| refused(Part::IpForwarding(machine.clone()), Refusal::Invalid("the machine must belong to one subnet of the network")))?;
            }
        }
        Ok(topology)
    }

    // --- [STRUCTURE]

    #[must_use]
    pub fn provider(&self, network: &str) -> Option<Provider> { self.networks.get(network).map(|(networks, _)| networks.provider()) }

    pub fn destinations(&self, network: &str, prefix: IpNet) -> impl Iterator<Item = IpNet> { self.routes(network, prefix).filter(|(_, via)| via.is_some()).map(|(destination, _)| destination) }

    #[must_use]
    pub fn keys(&self) -> BTreeSet<ResourceKey> {
        let parts = |(name, (_, spec)): (&String, &(Arc<dyn Networks>, NetworkSpec))| {
            let subnets = spec.subnets.iter().flat_map(|(prefix, subnet)| {
                let table = self.routes(name, *prefix).next().map(|_| Part::RouteTable(*prefix));
                let forwarding = subnet.routes.values().flatten().cloned().map(Part::IpForwarding);
                [Some(Part::Subnet(*prefix)), subnet.nat.as_ref().map(|_| Part::NatGateway(*prefix)), table].into_iter().flatten().chain(forwarding).collect_vec()
            });
            let ingress = spec.ingress.iter().flat_map(|rules| iter::once(Part::Firewall).chain(rules.iter().copied().map(IngressRule::canonical).map(Part::Ingress)));
            let parts = iter::once(Part::Network).chain(ingress).chain(self.peers(name).cloned().map(Part::Peering)).chain(subnets);
            parts.map(|part| ResourceKey { part, network: name.clone() }).collect_vec()
        };
        self.networks.iter().flat_map(parts).collect()
    }

    #[must_use]
    pub fn dependencies(&self, key: &ResourceKey) -> BTreeSet<ResourceKey> {
        let network = &key.network;
        let of = |part| ResourceKey { part, network: network.clone() };
        let spec = self.networks.get(network).map(|(_, spec)| spec);
        let parts = match &key.part {
            Part::Network => return BTreeSet::new(),
            Part::Subnet(_) => Vec::new(),
            Part::Peering(remote) => {
                let opener = (network < remote).then(|| ResourceKey { part: Part::Peering(network.clone()), network: remote.clone() });
                return opener.into_iter().chain([of(Part::Network), ResourceKey { part: Part::Network, network: remote.clone() }]).collect();
            }
            Part::Ingress(_) => vec![Part::Firewall],
            Part::Firewall => spec.into_iter().flat_map(|spec| spec.subnets.keys().copied().map(Part::Subnet)).collect(),
            Part::NatGateway(prefix) => vec![Part::Subnet(self.uplink(network, *prefix))],
            Part::IpForwarding(machine) => self.home(network, machine).map(Part::Subnet).into_iter().collect(),
            Part::RouteTable(prefix) => {
                let firewall = spec.and_then(|spec| spec.ingress.as_ref()).map(|_| Part::Firewall);
                iter::once(Part::Subnet(*prefix)).chain(firewall).chain(self.routes(network, *prefix).filter_map(|(_, via)| via)).collect()
            }
        };
        parts.into_iter().chain([Part::Network]).map(of).collect()
    }

    fn routes(&self, network: &str, prefix: IpNet) -> impl Iterator<Item = (IpNet, Option<Part>)> + use<> {
        let place = self.networks.get(network);
        let subnet = place.and_then(|(_, spec)| spec.subnets.get(&prefix));
        let stated = subnet.into_iter().flat_map(|subnet| &subnet.routes).map(|(destination, via)| (*destination, via.clone().map(Part::IpForwarding)));
        let translated = subnet.filter(|subnet| subnet.nat.is_some()).map(|_| (INTERNET, Some(Part::NatGateway(prefix))));
        let is_peered = place.is_some_and(|(networks, _)| networks.routes_peerings()) && subnet.is_some_and(|subnet| !subnet.machines.is_empty());
        let peered = self.peers(network).filter(|_| is_peered).flat_map(|peer| {
            let remote = self.networks.get(peer).into_iter().flat_map(|(_, remote)| &remote.subnets);
            remote.filter(|(_, neighbor)| !neighbor.machines.is_empty()).map(move |(range, _)| (*range, Some(Part::Peering(peer.clone()))))
        });
        stated.chain(translated).chain(peered).collect_vec().into_iter()
    }

    fn peers<'names>(&'names self, network: &str) -> impl Iterator<Item = &'names String> {
        let stated = self.networks.get(network).into_iter().flat_map(|(_, spec)| &spec.peers);
        let returned = self.networks.iter().filter(|(_, (_, spec))| spec.peers.contains(network)).map(|(name, _)| name);
        stated.chain(returned).unique().collect_vec().into_iter()
    }

    fn home(&self, network: &str, machine: &str) -> Option<IpNet> {
        let subnets = self.networks.get(network).into_iter().flat_map(|(_, spec)| &spec.subnets);
        subnets.filter(|(_, subnet)| subnet.machines.contains(machine)).map(|(prefix, _)| *prefix).exactly_one().ok()
    }

    fn uplink(&self, network: &str, prefix: IpNet) -> IpNet {
        let subnet = self.networks.get(network).and_then(|(_, spec)| spec.subnets.get(&prefix));
        subnet.and_then(|subnet| subnet.nat.as_ref()?.uplink).unwrap_or(prefix)
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> {
        let (mut wanted, mut pending) = (BTreeSet::new(), keys.into_iter().collect_vec());
        while let Some(key) = pending.pop() {
            pending.extend(self.dependencies(&key).into_iter().filter(|dependency| !wanted.contains(dependency)));
            wanted.insert(key);
        }
        let ranks = wanted.into_iter().chunk_by(|key| discriminant(&key.part)).into_iter().map(|(_, rank)| rank.collect_vec()).collect_vec();
        let mut observed = Observed::default();
        for rank in ranks {
            let found = join_all(rank.iter().map(async |key| self.read(key, &observed).await)).await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
            observed.extend(iter::zip(rank, found).filter_map(|(key, found)| Some((key, found?))));
        }
        Ok(observed)
    }

    async fn read(&self, key: &ResourceKey, held: &Observed) -> Result<Option<Observation<Resource>>, ProviderError> {
        let (Some(Wanted { owner, steps, .. }), Some((networks, spec))) = (self.wanted(key, held), self.networks.get(&key.network)) else { return Ok(None) };
        let Some(found) = steps.read(self.source(key), owner).await? else { return Ok(None) };
        let is_placed = match (&key.part, &found.observed) {
            (Part::Subnet(prefix), Resource::Subnet(subnet)) if let Some(place) = spec.subnets.get(prefix).and_then(|declared| declared.location.as_deref()) => {
                let places = [&found.location.region, &found.location.zone, &subnet.location];
                places.iter().all(|native| native.is_none()) || places.into_iter().any(|native| native.as_deref() == Some(place))
            }
            _ => networks.location().contains(networks.provider(), &found.location),
        };
        is_placed.ok_or_else(|| steps.provider().refuse(key, "it is outside the selected region or zone"))?;
        let network = held.get(&ResourceKey { part: Part::Network, network: key.network.clone() }).map(|network| &network.identity.id);
        let is_elsewhere = found.observed.try_as_subnet_ref().is_some_and(|subnet| Some(&subnet.network) != network);
        let is_taken_over = matches!(self.source(key), Source::Adopt(_)) && !steps.marks();
        Ok((!is_elsewhere).then(|| Observation { owner: found.owner.clone().or_else(|| is_taken_over.then_some(Owner::Request(owner))), ..found }))
    }

    pub async fn status(&self, key: &ResourceKey, operation: &Operation) -> Result<Progress, ProviderError> {
        match self.networks.get(&key.network) {
            Some((networks, _)) => Supplier::<Network>::status(&**networks, operation).await,
            None => Ok(Progress::Expired),
        }
    }

    // --- [PLANNING]

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let stated = self.keys().into_iter().filter(|key| key.network == network).map(|key| Ok(self.action(&key, observed, observed.get(&key))?.map(|action| (key, action))));
        let closings = self.closings(network, observed).map(|key| Ok((key, Action::Delete)));
        stated.filter_map(Result::transpose).chain(closings).collect()
    }

    pub fn closings(&self, network: &str, observed: &Observed) -> impl Iterator<Item = ResourceKey> {
        let of = |part| ResourceKey { part, network: network.to_owned() };
        let stated = self.networks.get(network).and_then(|(_, spec)| spec.ingress.as_ref()).map(|rules| rules.iter().copied().map(IngressRule::canonical).collect::<BTreeSet<_>>());
        let held = observed.get(&of(Part::Firewall)).and_then(|found| found.observed.try_as_firewall_ref());
        let closed = stated.zip(held).map_or_default(|(stated, held)| &held.ingress - &stated);
        closed.into_iter().map(Part::Ingress).map(of).collect_vec().into_iter()
    }

    pub fn action(&self, key: &ResourceKey, held: &Observed, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError> {
        let Some(Wanted { owner, is_known, steps }) = self.wanted(key, held) else { return Ok(Some(found.map_or(Action::Create, |_| Action::Update))) };
        let refused = |refusal: Refusal| Err(steps.provider().refuse(key, refusal));
        let Some(found) = found else { return if *self.source(key) == Source::Create { Ok(Some(Action::Create)) } else { refused(Refusal::Absent) } };
        match (steps.compare(found), self.source(key)) {
            (_, Source::Adopt(_)) if found.owner.is_none() => Ok(Some(Action::Adopt)),
            (Standing::Refused(refusal), _) => refused(refusal),
            (standing, Source::Create | Source::Adopt(_)) if !(found.is_owned_by(owner) || standing == Standing::Settled && found.owner.is_none()) => refused(Refusal::Foreign),
            _ if found.failure.is_some() => refused(Refusal::State("it has failed")),
            (Standing::Settled, _) if is_known => Ok(None),
            (Standing::Settled | Standing::Differs, Source::Read(_)) => refused(Refusal::Foreign),
            (Standing::Settled | Standing::Differs | Standing::Underway, _) => Ok(Some(Action::Update)),
        }
    }

    #[must_use]
    pub fn is_absent(&self, key: &ResourceKey, held: &Observed, found: Option<&Observation<Resource>>) -> bool {
        found.is_none_or(|found| self.wanted(key, held).is_some_and(|wanted| !found.is_owned_by(wanted.owner) || wanted.steps.removal(found) == Standing::Settled))
    }

    // --- [EXECUTION]

    pub async fn apply(&self, key: &ResourceKey, held: &Observed, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        let known = Submission { id: found.map(|found| found.identity.id.clone()), operation: None };
        let Some(action) = self.action(key, held, found)? else { return Ok(known) };
        let unresolved = || self.networks.get(&key.network).map(|(networks, _)| networks.provider().refuse(key, Refusal::State("a resource it refers to does not exist yet")));
        match self.wanted(key, held).filter(|wanted| wanted.is_known) {
            Some(wanted) if found.is_some_and(|found| action == Action::Update && wanted.steps.compare(found) == Standing::Underway) => Ok(known),
            Some(wanted) => wanted.steps.send(action, found, wanted.owner, attempt(request, action, key)).await,
            None => unresolved().map_or(Ok(known), Err),
        }
    }

    pub async fn delete(&self, key: &ResourceKey, held: &Observed, found: &Observation<Resource>, request: Uuid) -> Result<Submission, ProviderError> {
        let Some(Wanted { owner, steps, .. }) = self.wanted(key, held) else { return Ok(Submission { id: None, operation: None }) };
        found.is_owned_by(owner).ok_or_else(|| steps.provider().refuse(key, Refusal::Foreign))?;
        match steps.removal(found) {
            Standing::Settled | Standing::Underway => return Ok(Submission::new(&found.identity.id, None)),
            Standing::Refused(refusal) => return Err(steps.provider().refuse(key, refusal)),
            Standing::Differs => {}
        }
        match self.release(key, held, found, request).await? {
            Some(operation) => Ok(Submission::new(&found.identity.id, operation)),
            None => steps.send(Action::Delete, Some(found), owner, attempt(request, Action::Delete, key)).await,
        }
    }

    async fn release(&self, key: &ResourceKey, held: &Observed, found: &Observation<Resource>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let part = match key.part {
            Part::Network => Part::Firewall,
            Part::Subnet(prefix) | Part::NatGateway(prefix) => Part::RouteTable(prefix),
            _ => return Ok(None),
        };
        let inner = ResourceKey { part, network: key.network.clone() };
        let held = held.iter().chain([(key, found)]).map(|(key, held)| (key.clone(), held.clone())).collect();
        let (Some(Wanted { owner, steps, .. }), Some((networks, _))) = (self.wanted(&inner, &held), self.networks.get(&key.network)) else { return Ok(None) };
        let Some(content) = steps.read(self.source(&inner), owner).await?.filter(|content| content.is_owned_by(owner)) else { return Ok(None) };
        let (request, gateway) = (attempt(request, Action::Delete, &inner), NextHop::NatGateway(found.identity.id.clone()));
        match (&key.part, &content.observed) {
            (Part::NatGateway(_), Resource::RouteTable(table)) => {
                let routes = table.routes.iter().map(|route| (route.destination, route.next_hop.clone().filter(|hop| *hop != gateway))).collect::<BTreeMap<_, _>>();
                let is_used = table.routes.iter().any(|route| route.next_hop.as_ref() == Some(&gateway));
                let kept = Routing { network: &table.network, subnet: table.subnets.first().map_or_default(String::as_str), routes, members: Vec::new() };
                let content = content.clone().map(|_| table.clone());
                if is_used { Supplier::<RouteTable>::apply(&**networks, &content, &kept, request).await } else { Ok(None) }
            }
            _ => steps.send(Action::Delete, Some(&content), owner, request).await.map(|sent| sent.operation),
        }
    }

    pub async fn reconcile(&self, previous: Option<&Self>, request: Uuid, within: Duration) -> Result<Observed, ProviderError> {
        let kept = self.keys();
        let stated = previous.map_or_else(|| self.clone(), |previous| self.withdrawing(previous));
        for key in &kept {
            stated.settle(key, false, request, within).await?;
        }
        let observed = self.observe(kept.clone()).await?;
        for key in self.networks.keys().flat_map(|network| self.closings(network, &observed)) {
            self.settle(&key, true, request, within).await?;
        }
        if let Some(previous) = previous {
            let is_open = |key: &ResourceKey| self.networks.get(&key.network).is_some_and(|(_, spec)| spec.ingress.is_none());
            let is_dropped = |key: &ResourceKey| {
                let leaves = match key.part {
                    Part::Firewall => false,
                    Part::Ingress(_) => is_open(key),
                    _ => !matches!(previous.source(key), Source::Read(_)),
                };
                leaves && !kept.contains(key)
            };
            for key in previous.keys().into_iter().rev().filter(is_dropped) {
                previous.settle(&key, true, request, within).await?;
            }
        }
        self.observe(kept).await
    }

    fn withdrawing(&self, previous: &Self) -> Self {
        let subnets = |name: &String, spec: &NetworkSpec| {
            let withdrawn = |(prefix, subnet): (&IpNet, &SubnetSpec)| {
                let earlier = previous.networks.get(name).and_then(|(_, earlier)| earlier.subnets.get(prefix));
                let stated = self.routes(name, *prefix).map(|(destination, _)| destination).collect::<BTreeSet<_>>();
                let dropped = earlier.into_iter().flat_map(|earlier| earlier.routes.keys()).filter(|destination| !stated.contains(destination));
                (*prefix, SubnetSpec { routes: dropped.map(|destination| (*destination, None)).chain(subnet.routes.clone()).collect(), ..subnet.clone() })
            };
            spec.subnets.iter().map(withdrawn).collect()
        };
        let networks = self.networks.iter().map(|(name, (place, spec))| (name.clone(), (Arc::clone(place), NetworkSpec { subnets: subnets(name, spec), ..spec.clone() })));
        Self { networks: networks.collect(), machines: self.machines.clone() }
    }

    async fn settle(&self, key: &ResourceKey, leaves: bool, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let Some(provider) = self.provider(&key.network) else { return Ok(()) };
        let settled = async {
            let delays = || ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)).build();
            let (mut waits, mut last) = (delays(), None);
            loop {
                let held = self.observe([key.clone()]).await?;
                let sent = match held.get(key) {
                    found if leaves && self.is_absent(key, &held, found) => return Ok(()),
                    found if !leaves && self.action(key, &held, found)?.is_none() => return Ok(()),
                    _ if last.as_ref() == Some(&held) => {
                        sleep(waits.next().unwrap_or_default()).await;
                        continue;
                    }
                    Some(found) if leaves => self.delete(key, &held, found, request).await?,
                    found => self.apply(key, &held, found, request).await?,
                };
                waits = delays();
                while let Some(operation) = &sent.operation {
                    match self.status(key, operation).await? {
                        Progress::Pending { after } => sleep(after.or_else(|| waits.next()).unwrap_or_default()).await,
                        Progress::Failed { reason } => return Err(ProviderError::sdk(provider, "complete the network change")(reason)),
                        Progress::Finished | Progress::Expired | Progress::Awaiting(_) => break,
                    }
                }
                last = sent.operation.is_none().then_some(held);
            }
        };
        timeout(within, settled).await.unwrap_or_else(|_| Err(provider.refuse(key, Refusal::State("it was not ready in time")).unconfirmed()))
    }

    // --- [REQUESTS]

    fn source(&self, key: &ResourceKey) -> &Source {
        let spec = self.networks.get(&key.network).map(|(_, spec)| spec);
        let subnet = |prefix| spec.and_then(|spec| spec.subnets.get(prefix));
        let stated = match &key.part {
            Part::Network => spec.map(|spec| &spec.source),
            Part::Subnet(prefix) => subnet(prefix).map(|subnet| &subnet.source),
            Part::NatGateway(prefix) => subnet(prefix).and_then(|subnet| subnet.nat.as_ref()).map(|nat| &nat.source),
            _ => None,
        };
        stated.unwrap_or(&Source::Create)
    }

    fn wanted<'topology>(&'topology self, key: &'topology ResourceKey, held: &'topology Observed) -> Option<Wanted<'topology>> {
        let (networks, spec) = self.networks.get(&key.network)?;
        let networks = &**networks;
        let native = |part: Part| held.get(&ResourceKey { part, network: key.network.clone() });
        let network = || native(Part::Network).map(|network| network.identity.id.as_str());
        let subnet = |prefix: IpNet| native(Part::Subnet(prefix)).map(|found| found.identity.id.as_str());
        let (declared, derived) = (|prefix| spec.subnets.get(prefix), || Uuid::new_v5(&spec.owner, key.part.to_string().as_bytes()));
        let (mut owner, mut is_known) = (derived(), true);
        let steps: Box<dyn Steps> = match &key.part {
            Part::Network => {
                owner = spec.owner;
                Box::new(Declared::<Network, _> { supplier: networks, wanted: spec })
            }
            Part::Subnet(prefix) => {
                let segment = Segment { network: network()?, prefix: *prefix, location: declared(prefix)?.location.as_deref() };
                Box::new(Declared::<Subnet, _> { supplier: networks, wanted: segment })
            }
            Part::Firewall => {
                let subnets = spec.subnets.keys().filter_map(|prefix| Some((*prefix, subnet(*prefix)?))).collect();
                let perimeter = Perimeter { network: network()?, subnets, ..Perimeter::default() };
                Box::new(Declared::<Firewall, _> { supplier: networks, wanted: perimeter })
            }
            Part::Ingress(rule) => {
                owner = Uuid::new_v5(&spec.owner, Part::Firewall.to_string().as_bytes());
                let found = native(Part::Firewall)?;
                let firewall = found.observed.try_as_firewall_ref()?.clone();
                Box::new(Admission { supplier: networks, firewall: found.clone().map(|_| firewall), rule: *rule })
            }
            Part::NatGateway(prefix) => {
                let NatSpec { size, addresses, timeouts, .. } = declared(prefix)?.nat.as_ref()?;
                let translation = Translation { network: network()?, subnet: subnet(self.uplink(&key.network, *prefix))?, size: *size, addresses, timeouts: *timeouts };
                Box::new(Declared::<NatGateway, _> { supplier: networks.nat_gateways()?, wanted: translation })
            }
            Part::Peering(remote) => {
                let (peer, other) = (held.get(&ResourceKey { part: Part::Network, network: remote.clone() })?, self.networks.get(remote)?.1.owner);
                owner = Uuid::new_v5(&spec.owner.min(other), spec.owner.max(other).as_bytes());
                let connection = Connection { network: network()?, remote: &peer.identity.id, peer: peer.observed.try_as_network_ref()?, accepts: key.network < *remote };
                Box::new(Declared::<Peering, _> { supplier: networks, wanted: connection })
            }
            Part::IpForwarding(machine) => {
                let forwarder = Forwarder { network: network()?, subnet: subnet(self.home(&key.network, machine)?)?, machine: self.machines.get(machine)? };
                Box::new(Declared::<IpForwarding, _> { supplier: networks, wanted: forwarder })
            }
            Part::RouteTable(prefix) => {
                let hops = self.routes(&key.network, *prefix).map(|(destination, via)| {
                    let hop = via.as_ref().and_then(|via| next_hop(native(via.clone())?, destination));
                    is_known &= hop.is_some() || via.is_none();
                    (destination, hop)
                });
                let routes = hops.collect();
                let members = declared(prefix)?.machines.iter().filter_map(|machine| self.machines.get(machine)).collect();
                let routing = Routing { network: network()?, subnet: subnet(*prefix)?, routes, members };
                Box::new(Declared::<RouteTable, _> { supplier: networks, wanted: routing })
            }
        };
        Some(Wanted { owner, is_known, steps })
    }
}

fn attempt(request: Uuid, action: Action, key: &ResourceKey) -> Uuid { Uuid::new_v5(&request, format!("{action} {key}").as_bytes()) }

fn next_hop(found: &Observation<Resource>, destination: IpNet) -> Option<NextHop> {
    match &found.observed {
        Resource::NatGateway(_) => Some(NextHop::NatGateway(found.identity.id.clone())),
        Resource::Peering(_) => Some(NextHop::Peering(found.identity.id.clone())),
        Resource::IpForwarding(forwarding) if forwarding.enabled => {
            let reaches = |hop: &&NextHop| !matches!(hop, NextHop::Address(address) if address.is_ipv4() != destination.addr().is_ipv4());
            forwarding.next_hops.iter().find(reaches).cloned()
        }
        _ => None,
    }
}
