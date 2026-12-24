use core::mem::discriminant;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use derive_more::{Deref, DerefMut};
use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, Progress, Provider, ProviderError, Refusal, Standing, Submission};

use crate::networks::{Capability, Desired, Machine, Networks, Request};
use crate::resources::{IngressRule, NatGateway, NextHop, Peering, Placement, Resource, Route, RouteTable, State, Subnet, TimeoutSeconds};

// --- [VALUES] --------------------------------------------------------------------------

const INTERNET: IpNet = IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

const FORWARDS: &str = "a machine forwards traffic from its creation alone";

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

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Action {
    Create,
    Adopt,
    Update,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub key: ResourceKey,
    pub action: Action,
    pub dependencies: BTreeSet<ResourceKey>,
    pub machines: BTreeSet<String>,
}

impl fmt::Display for Change {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result { write!(line, "{} {}", self.action, self.key) }
}

#[derive(Debug, Clone)]
pub struct Topology {
    networks: BTreeMap<String, (Arc<dyn Networks>, NetworkSpec)>,
    machines: BTreeMap<String, Machine>,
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
            if let Some((prefix, _)) = spec.subnets.iter().find(|(_, subnet)| subnet.nat.is_some() && !place.has(Capability::HoldsNat)) {
                return Err(refused(Part::NatGateway(*prefix), Refusal::Unsupported("NAT gateways are created at DigitalOcean alone")));
            }
            for peer in &spec.peers {
                let peers = topology.networks.get(peer).is_some_and(|(remote, _)| peer != name && remote.provider() == place.provider());
                peers.ok_or_else(|| refused(Part::Peering(peer.clone()), Refusal::Invalid("a peering connects two networks of the topology at one provider")))?;
            }
            for prefix in spec.subnets.keys() {
                topology
                    .routes(name, *prefix)
                    .map(|(destination, _)| destination)
                    .all_unique()
                    .ok_or_else(|| refused(Part::RouteTable(*prefix), Refusal::Invalid("two routes have one destination")))?;
            }
            for machine in spec.subnets.values().flat_map(|subnet| subnet.routes.values().flatten()) {
                topology.home(name, machine).ok_or_else(|| refused(Part::IpForwarding(machine.clone()), Refusal::Invalid("the machine must belong to one subnet of the network")))?;
            }
        }
        Ok(topology)
    }

    fn withdrawing(&self, previous: &Self) -> Self {
        let networks = self.networks.iter().map(|(name, (networks, spec))| {
            let subnets = spec.subnets.iter().map(|(prefix, subnet)| {
                let kept = self.routes(name, *prefix).map(|(destination, _)| destination).collect::<BTreeSet<_>>();
                let dropped = previous.routes(name, *prefix).filter(|(destination, _)| !kept.is_empty() && !kept.contains(destination));
                let routes = dropped.map(|(destination, _)| (destination, None)).chain(subnet.routes.clone()).collect();
                (*prefix, SubnetSpec { routes, ..subnet.clone() })
            });
            (name.clone(), (networks.clone(), NetworkSpec { subnets: subnets.collect(), ..spec.clone() }))
        });
        Self { networks: networks.collect(), machines: self.machines.clone() }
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
            Part::Subnet(_) | Part::Peering(_) => Vec::new(),
            Part::Ingress(_) => vec![Part::Firewall],
            Part::Firewall => spec.into_iter().flat_map(|spec| spec.subnets.keys().copied().map(Part::Subnet)).collect(),
            Part::NatGateway(prefix) => vec![Part::Subnet(self.uplink(network, *prefix))],
            Part::IpForwarding(machine) => self.home(network, machine).map(Part::Subnet).into_iter().collect(),
            Part::RouteTable(prefix) => {
                let firewall = spec.and_then(|spec| spec.ingress.as_ref()).map(|_| Part::Firewall);
                iter::once(Part::Subnet(*prefix)).chain(firewall).chain(self.routes(network, *prefix).filter_map(|(_, via)| via)).collect()
            }
        };
        let remote = if let Part::Peering(remote) = &key.part {
            let opener = (network < remote).then(|| ResourceKey { part: Part::Peering(network.clone()), network: remote.clone() });
            opener.into_iter().chain([ResourceKey { part: Part::Network, network: remote.clone() }]).collect_vec()
        } else {
            Vec::new()
        };
        parts.into_iter().chain([Part::Network]).map(of).chain(remote).collect()
    }

    fn routes(&self, network: &str, prefix: IpNet) -> impl Iterator<Item = (IpNet, Option<Part>)> + use<> {
        let place = self.networks.get(network);
        let routes_peerings = place.is_some_and(|(networks, _)| networks.has(Capability::RoutesPeerings));
        let subnet = place.and_then(|(_, spec)| spec.subnets.get(&prefix));
        let stated = subnet.into_iter().flat_map(|subnet| &subnet.routes).map(|(destination, via)| (*destination, via.clone().map(Part::IpForwarding)));
        let translated = subnet.filter(|subnet| subnet.nat.is_some()).map(|_| (INTERNET, Some(Part::NatGateway(prefix))));
        let peers = subnet.filter(|subnet| !subnet.machines.is_empty() && routes_peerings).into_iter().flat_map(|_| self.peers(network));
        let peered = peers.flat_map(|peer| {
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

    fn unidentified(&self, key: &ResourceKey) -> BTreeSet<String> {
        let place = self.networks.get(&key.network);
        let named = match &key.part {
            Part::IpForwarding(machine) => vec![machine.clone()],
            Part::RouteTable(prefix) => {
                let gateways = self.routes(&key.network, *prefix).filter_map(|(_, via)| via.and_then(|via| if let Part::IpForwarding(machine) = via { Some(machine) } else { None }));
                let tagged = place.filter(|(networks, _)| networks.has(Capability::TagsMembers)).and_then(|(_, spec)| spec.subnets.get(prefix));
                gateways.chain(tagged.into_iter().flat_map(|subnet| subnet.machines.iter().cloned())).collect()
            }
            _ => Vec::new(),
        };
        named.into_iter().filter(|machine| !self.machines.contains_key(machine)).collect()
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> {
        let (mut wanted, mut pending) = (BTreeSet::new(), keys.into_iter().collect_vec());
        while let Some(key) = pending.pop() {
            pending.extend(self.dependencies(&key).into_iter().filter(|dependency| !wanted.contains(dependency)));
            wanted.insert(key);
        }
        let mut observed = Observed::default();
        for rank in ranked(wanted) {
            let found = join_all(rank.iter().map(async |key| match &key.part {
                Part::Ingress(rule) => Ok(admitted(&observed, &key.network, rule)),
                _ => self.read(key, &observed).await,
            }));
            let found = found.await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
            observed.extend(iter::zip(rank, found).filter_map(|(key, found)| Some((key, found?))));
        }
        Ok(observed)
    }

    async fn read(&self, key: &ResourceKey, held: &Observed) -> Result<Option<Observation<Resource>>, ProviderError> {
        let Some((networks, request)) = self.request(key, held) else { return Ok(None) };
        let found = networks.read(&request).await?.map(|found| networks.held(request.owner, request.source, found));
        let is_placed = |native: &Observation<Resource>| match (&request.desired, &native.observed) {
            (Desired::Subnet(wanted), Resource::Subnet(subnet)) if wanted.location.is_some() => {
                let places = [&native.location.region, &native.location.zone, &subnet.location];
                places.iter().all(|place| place.is_none()) || places.contains(&&wanted.location)
            }
            _ => networks.location().contains(networks.provider(), &native.location),
        };
        found.as_ref().is_none_or(is_placed).ok_or_else(|| networks.provider().refuse(key, "it is outside the selected region or zone"))?;
        Ok(found.filter(|found| found.observed.try_as_subnet_ref().is_none_or(|subnet| subnet.network == request.network_id())))
    }

    pub async fn status(&self, key: &ResourceKey, operation: &Operation) -> Result<Progress, ProviderError> {
        match self.networks.get(&key.network) {
            Some((networks, _)) => networks.progress(operation).await,
            None => Ok(Progress::Expired),
        }
    }

    // --- [PLANNING]

    pub fn plan(&self, previous: Option<&Self>, observed: &Observed) -> Result<Vec<Change>, ProviderError> {
        let changes = self.keys().into_iter().filter_map(|key| self.action(&key, observed, observed.get(&key)).map(|action| action.map(|action| self.change(&key, action))).transpose());
        let changes = changes.collect::<Result<Vec<_>, _>>()?;
        let removals = previous.into_iter().flat_map(|previous| self.dropped(previous).into_iter().filter(|key| !previous.is_absent(key, observed, observed.get(key))));
        let closings = self.networks.keys().flat_map(|network| self.closings(network, observed));
        let removals = closings.chain(removals).collect_vec();
        let removals = removals.iter().map(|key| {
            let dependents = removals.iter().filter(|other| previous.is_some_and(|previous| previous.dependencies(other).contains(key)));
            Change { dependencies: dependents.chain(changes.iter().map(|change| &change.key)).cloned().collect(), ..self.change(key, Action::Delete) }
        });
        let removals = removals.collect_vec();
        let ordered = changes.into_iter().chain(removals).scan(BTreeMap::<String, ResourceKey>::new(), |last, change| {
            let is_serial = self.networks.get(&change.key.network).is_some_and(|(networks, _)| networks.has(Capability::Serial));
            let preceding = last.insert(change.key.network.clone(), change.key.clone()).filter(|_| is_serial);
            Some(Change { dependencies: change.dependencies.into_iter().chain(preceding).collect(), ..change })
        });
        Ok(ordered.collect())
    }

    fn change(&self, key: &ResourceKey, action: Action) -> Change { Change { key: key.clone(), action, dependencies: self.dependencies(key), machines: self.unidentified(key) } }

    fn dropped(&self, previous: &Self) -> Vec<ResourceKey> {
        let kept = self.keys();
        let is_dropped = |key: &ResourceKey| !kept.contains(key) && !matches!(key.part, Part::Firewall | Part::Ingress(_)) && !matches!(previous.source(key), Source::Read(_));
        previous.keys().into_iter().filter(is_dropped).rev().collect()
    }

    #[must_use]
    pub fn is_absent(&self, key: &ResourceKey, held: &Observed, found: Option<&Observation<Resource>>) -> bool {
        match (found.map(|found| (&found.observed, found)), self.request(key, held)) {
            (None, _) => true,
            (Some((Resource::IpForwarding(forwarding), _)), _) => !forwarding.enabled,
            (Some((Resource::RouteTable(_), found)), Some((networks, asked))) if !networks.has(Capability::HoldsTables) =>
                asked.desired.own(found.clone()).observed.try_as_route_table_ref().is_some_and(|table| table.routes.is_empty()),
            (Some((observed, _)), _) => observed.is_default(),
        }
    }

    pub fn closings(&self, network: &str, observed: &Observed) -> impl Iterator<Item = ResourceKey> {
        let of = |part| ResourceKey { part, network: network.to_owned() };
        let stated = self.networks.get(network).and_then(|(_, spec)| spec.ingress.as_ref()).map(|rules| rules.iter().copied().map(IngressRule::canonical).collect::<BTreeSet<_>>());
        let held = observed.get(&of(Part::Firewall)).and_then(|found| found.observed.try_as_firewall_ref());
        let closed = stated.zip(held).map_or_default(|(stated, held)| &held.ingress - &stated);
        closed.into_iter().map(Part::Ingress).map(of).collect_vec().into_iter()
    }

    pub fn action(&self, key: &ResourceKey, held: &Observed, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError> {
        let Some((networks, request)) = self.request(key, held) else { return Ok(Some(found.map_or(Action::Create, |_| Action::Update))) };
        let refused = |refusal: Refusal| Err(networks.provider().refuse(key, refusal));
        match (request.source, found) {
            (Source::Create, None) => Ok(Some(Action::Create)),
            (Source::Read(_) | Source::Adopt(_), None) => refused(Refusal::Absent),
            (Source::Adopt(_), Some(found)) if found.owner.is_none() => Ok(Some(Action::Adopt)),
            (Source::Create, Some(Observation { owner: None, observed: Resource::Ingress(_), .. })) => Ok(None),
            (Source::Create | Source::Adopt(_), Some(found)) if !found.is_owned_by(request.owner) => refused(Refusal::Foreign),
            (_, Some(found)) if request.is_known && request.desired.is_met(found, networks.provider(), networks.has(Capability::SubnetsHoldRanges)) => Ok(None),
            (_, Some(found)) if found.failure.is_some() || matches!(found.observed.state(), Some(State::Deleting | State::Other(_))) => refused(Refusal::State("it is being deleted or has failed")),
            (Source::Read(_), Some(found)) if found.ready => refused(Refusal::Foreign),
            (_, Some(_)) => Ok(Some(Action::Update)),
        }
    }

    // --- [EXECUTION]

    pub async fn apply(&self, key: &ResourceKey, held: &Observed, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        let known = Submission { id: found.map(|found| found.identity.id.clone()), operation: None };
        let (Some(action), Some((networks, asked))) = (self.action(key, held, found)?, self.request(key, held)) else { return Ok(known) };
        asked.is_known.ok_or_else(|| networks.provider().refuse(key, Refusal::State("a resource it refers to does not exist yet")))?;
        let refused = |reason| Err(networks.provider().refuse(key, Refusal::Unsupported(reason)));
        match (action, found, &asked.desired) {
            (Action::Adopt, Some(found), _) => networks.adopt(found, asked.owner, request).await,
            (_, Some(found), _) if !found.ready && found.observed.settles() => Ok(known),
            (_, Some(_), Desired::Subnet(_)) => refused("its address range cannot change"),
            (_, _, Desired::IpForwarding { .. }) if !networks.has(Capability::SetsForwarding) => refused(FORWARDS),
            _ => networks.put(&asked, found, request).await,
        }
    }

    pub async fn delete(&self, key: &ResourceKey, held: &Observed, found: &Observation<Resource>, request: Uuid) -> Result<Submission, ProviderError> {
        let Some((networks, asked)) = self.request(key, held) else { return Ok(Submission { id: None, operation: None }) };
        let refused = |refusal: Refusal| Err(networks.provider().refuse(key, refusal));
        match &found.observed {
            _ if !found.is_owned_by(asked.owner) => return refused(Refusal::Foreign),
            Resource::Subnet(subnet) if subnet.default => return refused(Refusal::Unsupported("a network's default subnet is deleted with it")),
            Resource::IpForwarding(_) if !networks.has(Capability::SetsForwarding) => return refused(Refusal::Unsupported(FORWARDS)),
            observed if observed.state() == Some(&State::Deleting) => return Ok(Submission::new(&found.identity.id, None)),
            _ => {}
        }
        match self.release(key, held, found, request).await? {
            Some(operation) => Ok(Submission::new(&found.identity.id, operation)),
            None => networks.delete(&asked.desired.own(found.clone()), request).await,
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
        let Some((networks, mut asked)) = self.request(&inner, &held) else { return Ok(None) };
        let Some(content) = networks.read(&asked).await?.filter(|content| content.is_owned_by(asked.owner)) else { return Ok(None) };
        let gateway = NextHop::NatGateway(found.identity.id.clone());
        let submission = match (&key.part, &mut asked.desired, &content.observed) {
            (Part::NatGateway(_), Desired::RouteTable { routes, .. }, Resource::RouteTable(table)) => {
                if !table.routes.iter().any(|route| route.next_hop.as_ref() == Some(&gateway)) {
                    return Ok(None);
                }
                routes.iter_mut().for_each(|(destination, via)| *via = route_at(&table.routes, *destination).and_then(|route| route.next_hop.clone()).filter(|hop| *hop != gateway));
                networks.put(&asked, Some(&content), request).await?
            }
            _ => networks.delete(&asked.desired.own(content), request).await?,
        };
        Ok(submission.operation)
    }

    pub async fn reconcile(&self, previous: Option<&Self>, request: Uuid, within: Duration) -> Result<Observed, ProviderError> {
        let desired = previous.map_or_else(|| self.clone(), |previous| self.withdrawing(previous));
        let sender = |change: &Change| previous.filter(|_| change.action == Action::Delete && !matches!(change.key.part, Part::Ingress(_))).unwrap_or(&desired);
        let deadline = Instant::now() + within;
        let (mut waits, mut last, mut ordered) = (delays(), None, BTreeSet::new());
        loop {
            let mut observed = desired.observe(desired.keys()).await?;
            if let Some(previous) = previous {
                observed.extend(previous.observe(desired.dropped(previous)).await?.0);
            }
            let changes = desired.plan(previous, &observed)?;
            let Some(first) = changes.first() else { return desired.observe(desired.keys()).await };
            if last.as_ref() == Some(&observed) {
                sender(first).pause(&first.key, &mut waits, deadline).await?;
            }
            let pending = changes.iter().map(|change| &change.key).collect::<BTreeSet<_>>();
            let is_next = |change: &&Change| change.dependencies.iter().all(|key| !pending.contains(key)) && (change.action != Action::Create || !ordered.contains(&change.key));
            let by_network = changes.iter().filter(is_next).into_group_map_by(|change| &change.key.network).into_values();
            let sent = by_network.map(async |next| {
                let mut accepted = Vec::new();
                for change in next {
                    accepted.extend(sender(change).send(change, &observed, request, deadline).await?.map(|_| change.key.clone()));
                }
                Ok(accepted)
            });
            ordered.extend(join_all(sent).await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?.into_iter().flatten());
            last = Some(observed);
        }
    }

    async fn send(&self, change: &Change, held: &Observed, request: Uuid, deadline: Instant) -> Result<Option<String>, ProviderError> {
        let (key, request) = (&change.key, Uuid::new_v5(&request, change.to_string().as_bytes()));
        let found = if let Part::Ingress(rule) = &key.part { admitted(held, &key.network, rule) } else { held.get(key).cloned() };
        let Submission { id, operation } = match (change.action, &found) {
            (Action::Delete, Some(found)) => self.delete(key, held, found, request).await?,
            _ => self.apply(key, held, found.as_ref(), request).await?,
        };
        let mut waits = delays();
        while let Some(operation) = &operation {
            match self.status(key, operation).await? {
                Progress::Pending { after } => self.pause(key, &mut after.into_iter().chain(&mut waits), deadline).await?,
                Progress::Failed { reason } => return self.provider(&key.network).map_or(Ok(id), |provider| Err(ProviderError::sdk(provider, "complete the network change")(reason))),
                Progress::Finished | Progress::Expired | Progress::Awaiting(_) => break,
            }
        }
        Ok(id)
    }

    async fn pause(&self, key: &ResourceKey, waits: &mut (impl Iterator<Item = Duration> + Send), deadline: Instant) -> Result<(), ProviderError> {
        let wait = waits.next().unwrap_or_default();
        match self.provider(&key.network) {
            Some(provider) if Instant::now() + wait >= deadline => Err(provider.refuse(key, Refusal::State("it was not ready before the deadline")).unconfirmed()),
            _ => {
                sleep(wait).await;
                Ok(())
            }
        }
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

    fn owner(&self, key: &ResourceKey) -> Option<Uuid> {
        let owner = |network: &str| self.networks.get(network).map(|(_, spec)| spec.owner);
        let own = owner(&key.network)?;
        match &key.part {
            Part::Network => Some(own),
            Part::Peering(remote) => owner(remote).map(|other| Uuid::new_v5(&own.min(other), own.max(other).as_bytes())),
            Part::Ingress(_) => Some(Uuid::new_v5(&own, Part::Firewall.to_string().as_bytes())),
            part => Some(Uuid::new_v5(&own, part.to_string().as_bytes())),
        }
    }

    fn request<'request>(&'request self, key: &'request ResourceKey, held: &'request Observed) -> Option<(&'request dyn Networks, Request<'request>)> {
        let (networks, spec) = self.networks.get(&key.network)?;
        let native = |part: Part| held.get(&ResourceKey { part, network: key.network.clone() });
        let subnet_id = |prefix: IpNet| native(Part::Subnet(prefix)).map(|found| found.identity.id.as_str());
        let network = native(Part::Network);
        let network_id = || network.map(|network| network.identity.id.clone());
        let mut is_known = self.unidentified(key).is_empty();
        let desired = match &key.part {
            Part::Network => Desired::Network(spec),
            Part::Subnet(prefix) => {
                let location = spec.subnets.get(prefix).and_then(|subnet| subnet.location.clone());
                Desired::Subnet(Subnet { network: network_id()?, prefixes: BTreeSet::from([*prefix]), location, default: false })
            }
            Part::Firewall => Desired::Firewall { subnets: spec.subnets.keys().filter_map(|prefix| Some((*prefix, subnet_id(*prefix)?))).collect() },
            Part::Ingress(rule) => Desired::Ingress { firewall: &native(Part::Firewall)?.identity.id, rule: *rule },
            Part::NatGateway(prefix) => {
                let NatSpec { size, addresses, timeouts, .. } = spec.subnets.get(prefix)?.nat.as_ref()?;
                let subnet = subnet_id(self.uplink(&key.network, *prefix))?.to_owned();
                let placements = BTreeSet::from([Placement { network: network_id()?, subnet: Some(subnet), default_gateway: false }]);
                Desired::NatGateway(NatGateway { state: State::Active, size: *size, placements, addresses: addresses.clone(), timeouts: *timeouts })
            }
            Part::Peering(remote) => {
                let found = held.get(&ResourceKey { part: Part::Network, network: remote.clone() })?;
                Desired::Peering { remote: &found.identity.id, network: found.observed.try_as_network_ref()?, accepts: key.network < *remote }
            }
            Part::IpForwarding(machine) => Desired::IpForwarding { subnet: self.home(&key.network, machine).and_then(subnet_id)?, machine: self.machines.get(machine)? },
            Part::RouteTable(prefix) => {
                let hops = self.routes(&key.network, *prefix).map(|(destination, via)| {
                    let hop = via.as_ref().and_then(|via| next_hop(native(via.clone())?, destination));
                    is_known &= hop.is_some() || via.is_none();
                    (destination, hop)
                });
                let machines = spec.subnets.get(prefix).into_iter().flat_map(|subnet| &subnet.machines);
                Desired::RouteTable { subnet: subnet_id(*prefix)?, routes: hops.collect(), members: machines.filter_map(|machine| self.machines.get(machine)).collect() }
            }
        };
        let owner = self.owner(key).filter(|_| network.is_some() || key.part == Part::Network)?;
        Some((&**networks, Request { owner, source: self.source(key), network, desired, is_known }))
    }
}

fn ranked(keys: BTreeSet<ResourceKey>) -> Vec<Vec<ResourceKey>> { keys.into_iter().chunk_by(|key| discriminant(&key.part)).into_iter().map(|(_, rank)| rank.collect()).collect() }

fn route_at(routes: &BTreeSet<Route>, destination: IpNet) -> Option<&Route> { routes.iter().find(|route| route.destination == destination) }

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

fn admitted(held: &Observed, network: &str, rule: &IngressRule) -> Option<Observation<Resource>> {
    let found = held.get(&ResourceKey { part: Part::Firewall, network: network.to_owned() })?;
    let firewall = found.observed.try_as_firewall_ref()?;
    let owner = found.owner.clone().filter(|_| firewall.ingress.contains(rule));
    let is_admitted = owner.is_some() || firewall.unmanaged.iter().any(|other| other.covers(rule));
    is_admitted.then(|| Observation::new(&found.identity.id, &found.identity.immutable, owner, true, Resource::Ingress(*rule)))
}

fn delays() -> ExponentialBackoff { ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)).build() }

impl Resource {
    const fn settles(&self) -> bool { matches!(self, Self::Network(_) | Self::Subnet(_) | Self::NatGateway(_)) }

    const fn is_default(&self) -> bool { matches!(self, Self::Subnet(subnet) if subnet.default) }

    const fn state(&self) -> Option<&State> {
        match self {
            Self::NatGateway(NatGateway { state, .. }) | Self::Peering(Peering { state, .. }) => Some(state),
            _ => None,
        }
    }
}

impl Desired<'_> {
    fn own(&self, found: Observation<Resource>) -> Observation<Resource> {
        found.map(|observed| match (self, observed) {
            (Self::RouteTable { routes: declared, .. }, Resource::RouteTable(RouteTable { routes, network, subnets, inherited })) => {
                let routes = routes.into_iter().filter(|route| route.owned || declared.contains_key(&route.destination)).collect();
                Resource::RouteTable(RouteTable { network, subnets, routes, inherited })
            }
            (_, observed) => observed,
        })
    }

    fn is_met(&self, found: &Observation<Resource>, provider: Provider, subnets_hold_ranges: bool) -> bool {
        match (self, &found.observed) {
            (Self::Network(spec), Resource::Network(network)) => {
                let within = network.prefixes.iter().all(|held| spec.prefixes.iter().any(|range| range.contains(held)));
                found.ready && within && (subnets_hold_ranges || spec.prefixes.is_subset(&network.prefixes))
            }
            (Self::Subnet(wanted), Resource::Subnet(subnet)) => found.ready && wanted.prefixes.is_subset(&subnet.prefixes),
            (Self::Firewall { .. }, Resource::Firewall(_)) => found.ready,
            (Self::Ingress { rule, .. }, Resource::Ingress(held)) => held == rule,
            (Self::NatGateway(wanted), Resource::NatGateway(gateway)) =>
                found.ready && <NatGateway as zirbana_accounts::Resource>::compare(&found.clone().map(|_| gateway.clone()), &wanted, provider) == Standing::Settled,
            (Self::Peering { accepts, .. }, Resource::Peering(peering)) => peering.state == State::Active || !accepts && peering.state == State::Pending,
            (Self::IpForwarding { .. }, Resource::IpForwarding(forwarding)) => forwarding.enabled,
            (Self::RouteTable { subnet, routes, .. }, Resource::RouteTable(table)) => {
                let leads = |held: Option<&Route>, hop: &NextHop| held.is_some_and(|route| route.ready && route.next_hop.as_ref() == Some(hop));
                let is_routed = |(destination, hop): (&IpNet, &Option<NextHop>)| match (route_at(&table.routes, *destination), hop) {
                    (Some(route), Some(hop)) => leads(Some(route), hop),
                    (None, Some(hop)) => leads(route_at(&table.inherited, *destination), hop),
                    (held, None) => held.is_none(),
                };
                found.ready && table.subnets.contains(*subnet) && routes.iter().all(is_routed) && table.routes.iter().all(|route| !route.owned || routes.contains_key(&route.destination))
            }
            _ => false,
        }
    }
}
