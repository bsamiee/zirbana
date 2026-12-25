use core::error::Error;
use core::mem::discriminant;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{iter, ptr};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use derive_more::{Deref, DerefMut};
use futures::future::{join, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, Owner, Provider, ProviderError, Refusal, Standing, Submission, Supplier};
use zirbana_provisioning::execution::{Failure, Outputs, Run, Step};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};

use crate::group::{Goal, Group, Members};
use crate::networks::{Networks, Reach};
use crate::resources::{
    Connection, Firewall, Forwarder, INTERNET, IngressRule, IpForwarding, Machine, NatGateway, Network, NextHop, Occupant, Peering, Perimeter, Protocol, Resource, RouteTable, Routing, Segment,
    Subnet, TimeoutSeconds, Translation, overlap,
};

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
    pub ipv6: bool,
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
    pub ipv6: bool,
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

impl ResourceKey {
    pub(crate) fn beside(&self, part: Part) -> Self { Self { part, network: self.network.clone() } }

    pub(crate) fn enclosed(&self) -> Option<Self> {
        match self.part {
            Part::Network => Some(self.beside(Part::Firewall)),
            Part::Subnet(prefix) => Some(self.beside(Part::RouteTable(prefix))),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    #[display("network")]
    Network,
    #[display("subnet {_0}")]
    Subnet(IpNet),
    #[display("firewall")]
    Firewall,
    #[display("ingress beyond the stated rules")]
    Ingress,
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
pub struct Observed(#[serde_as(as = "Vec<(_, _)>")] pub(crate) BTreeMap<ResourceKey, Observation<Resource>>);

#[derive(Debug, Clone)]
struct Place {
    networks: Arc<dyn Networks>,
    spec: NetworkSpec,
    closes: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Topology {
    places: BTreeMap<String, Place>,
    machines: BTreeMap<String, Machine>,
}

// --- [DECLARATIONS]

#[async_trait]
pub(crate) trait Wanted: Send + Sync {
    fn claim(&self) -> (*const (), &Source, Uuid);

    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError>;

    fn action(&self, goal: Goal, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError>;

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError>;
}

struct Declared<'topology, T, Request> {
    key: &'topology ResourceKey,
    supplier: &'topology dyn Supplier<T>,
    source: &'topology Source,
    owner: Uuid,
    request: Option<Request>,
    is_whole: bool,
}

impl<T: TryFrom<Resource>, Request> Declared<'_, T, Request> {
    fn known(&self) -> Option<&Request> { self.request.as_ref().filter(|_| self.is_whole) }

    fn typed(found: Option<&Observation<Resource>>) -> Option<Observation<T>> { found.and_then(|found| T::try_from(found.observed.clone()).ok().map(|observed| found.clone().map(|_| observed))) }
}

#[async_trait]
impl<'topology, T, Request> Wanted for Declared<'topology, T, Request>
where
    T: zirbana_accounts::Resource<Request<'topology> = Request, Change<'topology> = Request> + TryFrom<Resource>,
    Request: Clone + Send + Sync,
    Resource: From<T>,
{
    fn claim(&self) -> (*const (), &Source, Uuid) { (ptr::from_ref(self.supplier).cast::<()>(), self.source, self.owner) }

    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError> {
        let found = match (self.source, &self.request) {
            (Source::Create, Some(request)) => self.supplier.recover(request, self.owner).await?,
            (Source::Create, None) => self.supplier.find(Lookup::Owner(self.owner)).await?,
            (Source::Read(id) | Source::Adopt(id), _) => self.supplier.find(Lookup::Id(id)).await?,
        };
        let is_unmarked = matches!(self.source, Source::Adopt(_)) && !self.supplier.marks();
        Ok(found
            .map(Observation::without_released_mark)
            .map(|found| Observation { owner: found.owner.clone().or_else(|| is_unmarked.then_some(Owner::Request(self.owner))), ..found.map(Resource::from) }))
    }

    fn action(&self, goal: Goal, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError> {
        let provider = self.supplier.provider();
        let refused = |refusal: Refusal| Err(provider.refuse(self.key, refusal));
        let found = match (goal, Self::typed(found), self.source) {
            (Goal::Absent, found, source) => {
                let is_held = |held: &Observation<T>| !matches!(source, Source::Read(_)) && held.is_owned_by(self.owner) && T::removal(held) != Standing::Settled;
                return Ok(found.filter(is_held).map(|_| Action::Remove));
            }
            (_, None, Source::Create) => return Ok(Some(Action::Create)),
            (_, None, Source::Read(_) | Source::Adopt(_)) => return refused(Refusal::Absent),
            (_, Some(found), _) => found,
        };
        let standing = self.request.as_ref().map_or(Standing::Differs, |request| T::compare(&found, request, provider));
        match (standing, self.source) {
            _ if let Some(reason) = &found.failure => Err(ProviderError::sdk(provider, "provide a network resource")(format!("{}: {reason}", self.key))),
            (_, Source::Adopt(_)) if found.owner.is_none() => Ok(Some(Action::Adopt)),
            (_, Source::Read(_)) if self.supplier.marks() && found.is_owned_by(self.owner) => Ok(Some(Action::Read)),
            (Standing::Differs, _) if self.key.part == Part::Firewall && found.owner.is_none() => Ok(Some(Action::Create)),
            (Standing::Refused(refusal), _) => refused(refusal),
            (standing, Source::Create | Source::Adopt(_)) if !(found.is_owned_by(self.owner) || standing == Standing::Settled && found.owner.is_none()) => refused(Refusal::Foreign),
            _ if self.known().is_none() => Ok(Some(Action::Update)),
            (Standing::Settled, _) => Ok(None),
            (Standing::Differs, Source::Read(_)) => refused(Refusal::Foreign),
            (Standing::Differs | Standing::Underway, _) => Ok(Some(Action::Update)),
        }
    }

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        let (provider, found) = (self.supplier.provider(), Self::typed(found));
        let operation = match (action, &found, self.known()) {
            (Action::Create, _, Some(wanted)) => return self.supplier.create(wanted.clone(), self.owner).await,
            (Action::Create | Action::Update, _, None) => return Err(provider.refuse(self.key, Refusal::State("a resource it refers to does not exist yet"))),
            (Action::Adopt, Some(found), _) => self.supplier.mark(found, self.owner).await?,
            (Action::Read, Some(found), _) => self.supplier.mark(found, Owner::NOBODY).await?,
            (Action::Remove, Some(found), _) if T::removal(found) == Standing::Differs => self.supplier.delete(found, request).await?,
            (Action::Update, Some(found), Some(wanted)) if T::compare(found, wanted, provider) == Standing::Differs => self.supplier.apply(found, wanted, request).await?,
            _ => None,
        };
        Ok(Submission { id: found.map(|found| found.identity.id), operation })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology {
    pub fn new(networks: impl IntoIterator<Item = (String, Arc<dyn Networks>, NetworkSpec)>, machines: BTreeMap<String, Machine>) -> Result<Self, ProviderError> {
        let topology = Self { places: networks.into_iter().map(|(name, supplier, spec)| (name, Place { networks: supplier, spec, closes: false })).collect(), machines };
        for (name, Place { networks: supplier, spec, .. }) in &topology.places {
            let refused = |part: Part, refusal: Refusal| supplier.provider().refuse(format_args!("{part} of {name}"), refusal);
            supplier.check(spec)?;
            let is_alone = topology.places.values().filter(|place| place.spec.owner == spec.owner).count() == 1;
            is_alone.ok_or_else(|| refused(Part::Network, Refusal::Invalid("each network needs an owner of its own, by which it is found again")))?;
            (!spec.ipv6 || supplier.assigns_ipv6()).ok_or_else(|| refused(Part::Network, Refusal::Unsupported("the provider assigns no IPv6 range to a network")))?;
            for (prefix, subnet) in &spec.subnets {
                (!subnet.ipv6 || spec.ipv6).ok_or_else(|| refused(Part::Subnet(*prefix), Refusal::Invalid("its network needs an IPv6 range too")))?;
                let is_inside = subnet.source != Source::Create || spec.prefixes.is_empty() || spec.prefixes.iter().any(|range| range.contains(prefix));
                is_inside.ok_or_else(|| refused(Part::Subnet(*prefix), Refusal::Invalid("a new subnet lies inside the ranges of its network")))?;
                let is_distinct = topology.routes(name, *prefix).map(|(destination, _)| destination).all_unique();
                is_distinct.ok_or_else(|| refused(Part::RouteTable(*prefix), Refusal::Invalid("two routes have one destination")))?;
                let is_translated = subnet.nat.is_none() || supplier.nat_gateways().is_some() && spec.subnets.contains_key(&topology.uplink(name, *prefix));
                is_translated.ok_or_else(|| refused(Part::NatGateway(*prefix), Refusal::Unsupported("the provider needs a NAT gateway and its uplink a subnet of the network")))?;
                let homeless = subnet.routes.values().flatten().find(|machine| topology.home(name, machine).is_none());
                homeless.map_or(Ok(()), |machine| Err(refused(Part::IpForwarding(machine.clone()), Refusal::Invalid("the machine must belong to one subnet of the network"))))?;
            }
            for peer in &spec.peers {
                let remote = topology.places.get(peer).filter(|remote| peer != name && remote.networks.provider() == supplier.provider());
                let remote = remote.ok_or_else(|| refused(Part::Peering(peer.clone()), Refusal::Invalid("a peering connects two networks of the topology at one provider")))?;
                let is_apart = spec.ranges().cartesian_product(remote.spec.ranges()).all(|(local, other)| !overlap(local, other));
                is_apart.ok_or_else(|| refused(Part::Peering(peer.clone()), Refusal::Invalid("the ranges of peered networks overlap")))?;
            }
        }
        Ok(topology)
    }

    // --- [STRUCTURE]

    #[must_use]
    pub fn provider(&self, network: &str) -> Option<Provider> { self.places.get(network).map(|place| place.networks.provider()) }

    #[must_use]
    pub fn ingress(&self, network: &str) -> Option<BTreeSet<IngressRule>> {
        let stated = self.places.get(network)?.spec.ingress.as_ref()?;
        Some(stated.iter().map(|rule| IngressRule { source: rule.source.trunc(), ..*rule }).chain(self.inside(network)).collect())
    }

    fn inside(&self, network: &str) -> impl Iterator<Item = IngressRule> + use<> {
        let place = self.places.get(network);
        let is_missing = |reach: Reach| place.is_some_and(|place| place.networks.admits() < reach);
        let peers = self.peers(network).filter(|_| is_missing(Reach::Peers)).filter_map(|peer| self.places.get(peer));
        let ranges = place.filter(|_| is_missing(Reach::Network)).into_iter().chain(peers).flat_map(|place| place.spec.ranges()).copied().collect_vec();
        IpNet::aggregate(&ranges).into_iter().map(|source| IngressRule { protocol: Protocol::Any, source: source.trunc() })
    }

    #[must_use]
    pub fn keys(&self) -> BTreeSet<ResourceKey> {
        let parts = |(name, Place { spec, closes, .. }): (&String, &Place)| {
            let subnets = spec.subnets.iter().flat_map(|(prefix, subnet)| {
                let table = self.routes(name, *prefix).next().map(|_| Part::RouteTable(*prefix));
                let forwarding = subnet.routes.values().flatten().cloned().map(Part::IpForwarding);
                [Some(Part::Subnet(*prefix)), subnet.nat.as_ref().map(|_| Part::NatGateway(*prefix)), table].into_iter().flatten().chain(forwarding)
            });
            let ingress = spec.ingress.iter().map(|_| Part::Firewall).chain((spec.ingress.is_some() || *closes).then_some(Part::Ingress));
            let parts = iter::once(Part::Network).chain(ingress).chain(self.peers(name).cloned().map(Part::Peering)).chain(subnets);
            parts.map(|part| ResourceKey { part, network: name.clone() }).collect_vec()
        };
        self.places.iter().flat_map(parts).collect()
    }

    #[must_use]
    pub fn dependencies(&self, key: &ResourceKey) -> BTreeSet<ResourceKey> {
        let network = &key.network;
        let Some(Place { spec, .. }) = self.places.get(network) else { return BTreeSet::new() };
        let firewall = spec.ingress.iter().map(|_| Part::Firewall);
        let local = match &key.part {
            Part::Network => return BTreeSet::new(),
            Part::Subnet(_) | Part::Peering(_) => Vec::new(),
            Part::Firewall => spec.subnets.keys().copied().map(Part::Subnet).collect(),
            Part::Ingress => vec![Part::Firewall],
            Part::NatGateway(prefix) => firewall.chain([Part::Subnet(self.uplink(network, *prefix))]).collect(),
            Part::IpForwarding(machine) => self.home(network, machine).map(Part::Subnet).into_iter().collect(),
            Part::RouteTable(prefix) => firewall.chain([Part::Subnet(*prefix)]).chain(self.routes(network, *prefix).filter_map(|(_, via)| via)).collect(),
        };
        let remote = key.part.try_as_peering_ref().into_iter().flat_map(|peer| {
            let parts = iter::once(Part::Network).chain((network < peer).then(|| Part::Peering(network.clone())));
            parts.map(|part| ResourceKey { part, network: peer.clone() })
        });
        local.into_iter().chain([Part::Network]).map(|part| key.beside(part)).chain(remote).collect()
    }

    fn routes(&self, network: &str, prefix: IpNet) -> impl Iterator<Item = (IpNet, Option<Part>)> + use<> {
        let place = self.places.get(network);
        let subnet = place.and_then(|place| place.spec.subnets.get(&prefix));
        let stated = subnet.into_iter().flat_map(|subnet| &subnet.routes).map(|(destination, via)| (*destination, via.clone().map(Part::IpForwarding)));
        let is_led = place.is_some_and(|place| place.networks.routes_nat_gateways());
        let translated = subnet.filter(|subnet| is_led && subnet.nat.is_some()).map(|_| (INTERNET[0], Some(Part::NatGateway(prefix))));
        let is_peered = place.is_some_and(|place| place.networks.routes_peerings()) && subnet.is_some_and(|subnet| !subnet.machines.is_empty());
        let peered = self.peers(network).filter(|_| is_peered).flat_map(|peer| {
            let remote = self.places.get(peer).into_iter().flat_map(|remote| &remote.spec.subnets);
            remote.filter(|(_, neighbor)| !neighbor.machines.is_empty()).map(move |(range, _)| (*range, Some(Part::Peering(peer.clone()))))
        });
        stated.chain(translated).chain(peered).collect_vec().into_iter()
    }

    fn peers<'names>(&'names self, network: &str) -> impl Iterator<Item = &'names String> {
        let stated = self.places.get(network).into_iter().flat_map(|place| &place.spec.peers);
        let returned = self.places.iter().filter(|(_, place)| place.spec.peers.contains(network)).map(|(name, _)| name);
        stated.chain(returned).unique().collect_vec().into_iter()
    }

    fn home(&self, network: &str, machine: &str) -> Option<IpNet> {
        let subnets = self.places.get(network).into_iter().flat_map(|place| &place.spec.subnets);
        subnets.filter(|(_, subnet)| subnet.machines.contains(machine)).map(|(prefix, _)| *prefix).exactly_one().ok()
    }

    fn uplink(&self, network: &str, prefix: IpNet) -> IpNet {
        let subnet = self.places.get(network).and_then(|place| place.spec.subnets.get(&prefix));
        subnet.and_then(|subnet| subnet.nat.as_ref()?.uplink).unwrap_or(prefix)
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> { self.observe_beside(Observed::default(), keys).await }

    pub(crate) async fn observe_beside(&self, mut observed: Observed, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> {
        let (mut waiting, mut asked) = (BTreeSet::new(), keys.into_iter().collect_vec());
        while let Some(key) = asked.pop() {
            let is_open = |needed: &ResourceKey| if needed.part == Part::Firewall { key.part == Part::Ingress } else { !observed.contains_key(needed) };
            let is_read = |needed: &ResourceKey| !waiting.contains(needed) && is_open(needed);
            asked.extend(self.dependencies(&key).into_iter().filter(is_read));
            waiting.insert(key);
        }
        observed.retain(|key, _| !waiting.contains(key));
        while !waiting.is_empty() {
            let (rank, later) = waiting.iter().cloned().partition::<BTreeSet<_>, _>(|key| self.dependencies(key).is_disjoint(&waiting));
            let found = join_all(rank.iter().map(async |key| self.read(key, &observed).await)).await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
            observed.extend(iter::zip(rank, found).filter_map(|(key, found)| Some((key, found?))));
            waiting = later;
        }
        Ok(observed)
    }

    async fn read(&self, key: &ResourceKey, observed: &Observed) -> Result<Option<Observation<Resource>>, ProviderError> {
        if key.part == Part::Ingress {
            return Ok(observed.get(&key.beside(Part::Firewall)).cloned());
        }
        let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
        let wanted = self.wanted(key, observed).filter(|_| key.part == Part::Network || network.is_some());
        let (Some(wanted), Some(Place { networks, spec, .. })) = (wanted, self.places.get(&key.network)) else { return Ok(None) };
        let Some(found) = wanted.read().await? else { return Ok(None) };
        let place = match key.part {
            Part::Subnet(prefix) => Some(prefix),
            Part::NatGateway(prefix) => Some(self.uplink(&key.network, prefix)),
            _ => None,
        };
        let is_located = place.and_then(|prefix| spec.subnets.get(&prefix)).is_some_and(|subnet| subnet.location.is_some());
        let is_placed = is_located || networks.location().contains(networks.provider(), &found.location);
        is_placed.ok_or_else(|| networks.provider().refuse(key, "it is outside the selected region or zone"))?;
        let is_elsewhere = found.observed.try_as_subnet_ref().is_some_and(|subnet| Some(&subnet.network) != network);
        Ok((!is_elsewhere).then_some(found))
    }

    // --- [CHANGES]

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        self.actions(Goal::Stated, self.keys().into_iter().filter(|key| key.network == network), observed)
    }

    pub(crate) fn actions(&self, goal: Goal, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let due = keys.into_iter().filter_map(|key| {
            let found = observed.get(&key);
            let is_closed = key.part == Part::Ingress && found.is_none_or(|found| found.owner.is_none());
            let action = self.wanted(&key, observed).filter(|_| !is_closed)?.action(goal, found);
            action.transpose().map(|action| Ok((key, action?)))
        });
        due.collect()
    }

    pub(crate) fn supplier(&self, network: &str) -> Option<&dyn Networks> { self.places.get(network).map(|place| &*place.networks) }

    fn pending(&self, observed: &Observed) -> Result<BTreeSet<ResourceKey>, ProviderError> {
        let due = self.actions(Goal::Stated, self.keys(), observed)?.into_iter().map(|(key, _)| key).collect::<BTreeSet<_>>();
        let is_awaited = |key: &ResourceKey| match &key.part {
            Part::IpForwarding(machine) => !self.machines.contains_key(machine) || self.home(&key.network, machine).is_none(),
            Part::NatGateway(prefix) => !self.places.get(&key.network).is_some_and(|place| place.spec.subnets.contains_key(&self.uplink(&key.network, *prefix))),
            _ => false,
        };
        let is_due = |key: &ResourceKey| {
            let needed = self.dependencies(key);
            let is_outgrown = matches!(key.part, Part::Peering(_)) && !needed.is_disjoint(&due);
            (is_outgrown || due.contains(key)) && !needed.iter().chain([key]).any(is_awaited)
        };
        Ok(self.keys().into_iter().filter(is_due).collect())
    }

    pub async fn removals(&self, previous: &Self, observed: &Observed) -> Result<Observed, ProviderError> {
        let (stated, unread) = (self.succeeding(previous), Observed::default());
        let kept = stated.keys();
        let is_claimed = |left: Box<dyn Wanted + '_>| kept.iter().filter_map(|key| stated.wanted(key, &unread)).any(|held| held.claim() == left.claim());
        let is_left = |key: &ResourceKey| key.part != Part::Ingress && !previous.wanted(key, &unread).is_some_and(is_claimed);
        let left = previous.keys().into_iter().filter(is_left).flat_map(|key| key.enclosed().filter(is_left).into_iter().chain([key])).collect::<BTreeSet<_>>();
        let mut leaving = previous.observe(left.iter().cloned()).await?;
        let dropped = previous.actions(Goal::Absent, left, &leaving)?.into_iter().map(|(key, _)| key).collect::<BTreeSet<_>>();
        let is_kept = |found: &Observation<Resource>| observed.values().any(|held| held.identity == found.identity && discriminant(&held.observed) == discriminant(&found.observed));
        leaving.retain(|key, found| dropped.contains(key) && !is_kept(found));
        Ok(leaving)
    }

    pub async fn reconcile(&self, previous: Option<&Self>, limit: Duration) -> Result<Observed, ProviderError> {
        let nothing = Self::default();
        let earlier = previous.unwrap_or(&nothing);
        let stated = self.succeeding(earlier);
        let observed = stated.observe(stated.keys()).await?;
        let (pending, leaving) = (stated.pending(&observed)?, self.removals(earlier, &observed).await?);
        if pending.is_empty() && leaving.is_empty() {
            return Ok(observed);
        }

        let overlaps = |key: &ResourceKey, left: &Observation<Resource>| {
            let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
            let held = left.observed.try_as_subnet_ref().filter(|held| Some(&held.network) == network);
            key.part.try_as_subnet_ref().zip(held).is_some_and(|(prefix, held)| held.prefixes.iter().any(|range| overlap(range, prefix)))
        };
        let obstructed = pending.iter().filter(|key| leaving.values().any(|left| overlaps(key, left))).cloned().collect::<BTreeSet<_>>();
        let obstacles = leaving.iter().filter(|(_, left)| obstructed.iter().any(|key| overlaps(key, left))).map(|(key, _)| key.clone()).collect::<BTreeSet<_>>();
        let with_users = |held: &BTreeSet<ResourceKey>| {
            let is_in_the_way = |key: &&ResourceKey| held.contains(*key) || !earlier.dependencies(key).is_disjoint(held);
            leaving.keys().filter(is_in_the_way).cloned().collect::<BTreeSet<_>>()
        };
        let obstacles = with_users(&with_users(&obstacles));

        let gone = leaving.values().map(|found| &found.identity.id).collect_vec();
        let emptied = leaving.iter().filter_map(|(key, found)| Some((key, earlier.supplier(&key.network)?, found)));
        let emptied = join_all(emptied.map(async |(key, networks, found)| {
            let id = &found.identity.id;
            let (others, refusal) = match &found.observed {
                Resource::Network(_) => {
                    let (parts, occupants) = join(networks.contents(id), networks.default_occupants(id)).await;
                    let parts = parts?.into_iter().map(|held| held.identity.id).filter(|part| !gone.contains(&part));
                    (parts.chain(occupants?.iter().map(ToString::to_string)).collect_vec(), Refusal::Foreign)
                }
                Resource::Subnet(subnet) if obstacles.contains(key) => {
                    let occupants = networks.occupants(&subnet.network, id).await?.into_iter();
                    let staying = occupants.filter(|occupant| !matches!(occupant, Occupant::NatGateway(gateway) if gone.contains(&gateway)));
                    (staying.map(|occupant| occupant.to_string()).collect(), Refusal::State("a new subnet takes over its range, so it has to leave first"))
                }
                _ => return Ok(()),
            };
            others.is_empty().ok_or_else(|| networks.provider().refuse(format_args!("{} inside {key}", others.join(", ")), refusal))
        }));
        emptied.await.into_iter().collect::<Result<(), ProviderError>>()?;

        if obstructed.is_empty() {
            let dropped = leaving.keys().cloned().collect::<BTreeSet<_>>();
            stated.converge(Goal::Stated, &pending, observed, limit).await?;
            earlier.converge(Goal::Absent, &dropped, leaving, limit).await?;
            if dropped.is_empty() { stated.observe(stated.keys()).await } else { Box::pin(stated.reconcile(None, limit)).await }
        } else {
            let mut vacated = stated.clone();
            for (network, place) in &mut vacated.places {
                place.spec.subnets.retain(|prefix, _| !obstructed.contains(&ResourceKey { part: Part::Subnet(*prefix), network: network.clone() }));
            }
            vacated.converge(Goal::Stated, &vacated.pending(&observed)?, observed, limit).await?;
            earlier.converge(Goal::Absent, &obstacles, leaving, limit).await?;
            Box::pin(self.reconcile(previous, limit)).await
        }
    }

    async fn converge(&self, goal: Goal, keys: &BTreeSet<ResourceKey>, observed: Observed, limit: Duration) -> Result<(), ProviderError> {
        let within = Some(SignedDuration::try_from(limit).unwrap_or(SignedDuration::MAX));
        let changes = keys.iter().map(|key| {
            let dependencies = match goal {
                Goal::Absent => keys.iter().filter(|user| self.dependencies(user).contains(key)).cloned().collect::<BTreeSet<_>>(),
                Goal::Stated | Goal::Usable => &self.dependencies(key) & keys,
            };
            Change { address: key.clone(), action: Action::Update, reason: Reason::Requested, work: (), dependencies, recorded: false, within, .. }
        });
        let known = Mutex::new(observed);
        let advance = async |step: &mut Step<'_, ResourceKey, _>, ()| {
            if let Some(mut group) = Group::new(self, [step.change.address.clone()], goal) {
                group.known = known.lock().clone();
                let held = group.recorded(None, step.request.id);
                match goal {
                    Goal::Absent => step.remove(&group as &dyn Supplier<Members>, &held).await?,
                    Goal::Stated | Goal::Usable => {
                        let members = step.change(&group as &dyn Supplier<Members>, &held, (), None).await?.observed;
                        known.lock().extend(members.found.0);
                    }
                }
            }
            Ok::<_, Failure<ResourceKey, ProviderError>>(Outputs::default())
        };
        let unfinished = |key: &ResourceKey, error: Box<dyn Error + Send + Sync>| Some(ProviderError::sdk(self.provider(&key.network)?, "reconcile the networks")(error).unconfirmed());
        let run = Run { limit: NonZero::<usize>::MAX, stop: CancellationToken::new(), .. };
        let failed = match Graph::new(changes, []) {
            Ok(graph) => graph.execute(&run, advance).await.failed.into_iter().find_map(|(key, failure)| match failure {
                Failure::Effect(error) => Some(error),
                Failure::Change(error) => unfinished(&key, error.into()),
            }),
            Err(invalid) => keys.first().and_then(|key| unfinished(key, invalid.into())),
        };
        failed.map_or(Ok(()), Err)
    }

    fn succeeding(&self, earlier: &Self) -> Self {
        let places = self.places.iter().map(|(name, Place { networks, spec, closes })| {
            let before = earlier.places.iter().find(|(_, place)| place.spec.owner == spec.owner);
            let withdrawn = |(prefix, subnet): (&IpNet, &SubnetSpec)| {
                let stated = self.routes(name, *prefix).map(|(destination, _)| destination).collect::<BTreeSet<_>>();
                let dropped = before.into_iter().flat_map(|(before, _)| earlier.routes(before, *prefix)).map(|(destination, _)| destination);
                let dropped = dropped.filter(|destination| !stated.is_empty() && !stated.contains(destination)).map(|destination| (destination, None));
                (*prefix, SubnetSpec { routes: dropped.chain(subnet.routes.clone()).collect(), ..subnet.clone() })
            };
            let closes = *closes || before.is_some_and(|(_, place)| place.spec.ingress.is_some());
            (name.clone(), Place { networks: Arc::clone(networks), spec: NetworkSpec { subnets: spec.subnets.iter().map(withdrawn).collect(), ..spec.clone() }, closes })
        });
        Self { places: places.collect(), machines: self.machines.clone() }
    }

    // --- [DECLARATIONS]

    pub(crate) fn wanted<'topology>(&'topology self, key: &'topology ResourceKey, observed: &'topology Observed) -> Option<Box<dyn Wanted + 'topology>> {
        let Place { networks, spec, .. } = self.places.get(&key.network)?;
        let supplier = &**networks;
        let native = |part: Part| observed.get(&key.beside(part));
        let id = |part: Part| native(part).map(|found| found.identity.id.as_str());
        let derived = |part: &Part| Uuid::new_v5(&spec.owner, part.to_string().as_bytes());
        let (network, owner, created) = (id(Part::Network), derived(&key.part), &Source::Create);
        Some(match &key.part {
            Part::Network => Box::new(Declared::<Network, _> { key, supplier, source: &spec.source, owner: spec.owner, request: Some(spec), is_whole: true }),
            Part::Subnet(prefix) => {
                let SubnetSpec { source, location, ipv6, .. } = spec.subnets.get(prefix)?;
                let request = network.map(|network| Segment { network, prefix: *prefix, ipv6: *ipv6, location: location.as_deref() });
                Box::new(Declared::<Subnet, _> { key, supplier, source, owner, request, is_whole: true })
            }
            Part::Firewall | Part::Ingress => {
                let is_private = |prefix: &IpNet| self.routes(&key.network, *prefix).any(|(destination, via)| destination.prefix_len() == 0 && destination.contains(prefix) && via.is_some());
                let guarded = spec.subnets.keys().filter(|_| spec.ingress.is_some());
                let made = guarded.clone().filter_map(|prefix| Some((*prefix, native(Part::Subnet(*prefix))?))).collect_vec();
                let is_whole = made.len() == guarded.count();
                let ranges = |(prefix, found): (IpNet, &'topology Observation<Resource>)| {
                    let assigned = found.observed.try_as_subnet_ref().into_iter().flat_map(|subnet| &subnet.prefixes).copied().filter(|range| range.addr().is_ipv6());
                    iter::once(prefix).chain(assigned).map(move |range| (range, found.identity.id.as_str()))
                };
                let subnets = made.iter().copied().flat_map(ranges).collect();
                let private = made.iter().copied().filter(|(prefix, _)| is_private(prefix)).flat_map(ranges).map(|(range, _)| range).collect();
                let held = native(Part::Firewall).and_then(|found| found.observed.try_as_firewall_ref());
                let ingress = self.ingress(&key.network).unwrap_or_else(|| self.inside(&key.network).filter(|rule| held.is_some_and(|held| held.ingress.contains(rule))).collect());
                let request = network.map(|network| Perimeter { network, subnets, private, ingress, closes: key.part == Part::Ingress });
                Box::new(Declared::<Firewall, _> { key, supplier, source: created, owner: derived(&Part::Firewall), request, is_whole })
            }
            Part::NatGateway(prefix) => {
                let NatSpec { source, size, addresses, timeouts, .. } = spec.subnets.get(prefix)?.nat.as_ref()?;
                let place = network.zip(id(Part::Subnet(self.uplink(&key.network, *prefix))));
                let request = place.map(|(inside, subnet)| Translation { network: inside, subnet, size: *size, addresses, timeouts: *timeouts });
                Box::new(Declared::<NatGateway, _> { key, supplier: supplier.nat_gateways()?, source, owner, request, is_whole: true })
            }
            Part::Peering(remote) => {
                let other = self.places.get(remote)?.spec.owner;
                let peer = observed.get(&ResourceKey { part: Part::Network, network: remote.clone() }).and_then(|peer| Some((&*peer.identity.id, peer.observed.try_as_network_ref()?)));
                let request = network.zip(peer).map(|(local, (remote_id, peer))| Connection { network: local, remote: remote_id, peer, accepts: key.network < *remote });
                Box::new(Declared::<Peering, _> { key, supplier, source: created, owner: Uuid::new_v5(&spec.owner.min(other), spec.owner.max(other).as_bytes()), request, is_whole: true })
            }
            Part::IpForwarding(machine) => {
                let subnet = self.home(&key.network, machine).and_then(|prefix| id(Part::Subnet(prefix)));
                let request = network.zip(subnet).zip(self.machines.get(machine)).map(|((network, subnet), machine)| Forwarder { network, subnet, machine });
                Box::new(Declared::<IpForwarding, _> { key, supplier, source: created, owner, request, is_whole: true })
            }
            Part::RouteTable(prefix) => {
                let hops = self.routes(&key.network, *prefix).map(|(destination, via)| (destination, via.map(|via| next_hop(native(via)?, destination)))).collect_vec();
                let is_whole = hops.iter().all(|(_, hop)| *hop != Some(None));
                let members = spec.subnets.get(prefix)?.machines.iter().filter_map(|machine| self.machines.get(machine)).collect();
                let routes = hops.into_iter().map(|(destination, hop)| (destination, hop.flatten())).collect();
                let request = network.zip(id(Part::Subnet(*prefix))).map(|(network, subnet)| Routing { network, subnet, routes, members });
                Box::new(Declared::<RouteTable, _> { key, supplier, source: created, owner, request, is_whole })
            }
        })
    }
}

impl NetworkSpec {
    fn ranges(&self) -> impl Iterator<Item = &IpNet> + Clone { self.prefixes.iter().chain(self.subnets.keys()) }
}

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
