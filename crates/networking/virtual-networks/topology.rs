use core::iter;
use core::mem::discriminant;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use derive_more::{Deref, DerefMut};
use futures::future::{OptionFuture, join, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, Owner, Provider, ProviderError, Refusal, Standing, Submission, Supplier};
use zirbana_provisioning::execution::{ChangeError, Failure, Outputs, Run, Step};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};

use crate::group::{Goal, Group, Members};
use crate::networks::{Networks, Reach};
use crate::resources::{
    Connection, Firewall, Forwarder, INTERNET, IngressRule, IpForwarding, Machine, NatGateway, Network, NextHop, Peering, Perimeter, Protocol, Resource, RouteTable, Routing, Segment, Subnet,
    TimeoutSeconds, Translation,
};

// --- [VALUES] --------------------------------------------------------------------------

const UNRESOLVED: Refusal = Refusal::State("a resource it refers to does not exist yet");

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

impl ResourceKey {
    pub(crate) fn enclosed(&self) -> Option<Self> {
        let part = match self.part {
            Part::Network => Part::Firewall,
            Part::Subnet(prefix) => Part::RouteTable(prefix),
            _ => return None,
        };
        Some(Self { part, network: self.network.clone() })
    }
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
pub struct Observed(#[serde_as(as = "Vec<(_, _)>")] BTreeMap<ResourceKey, Observation<Resource>>);

impl FromIterator<(ResourceKey, Observation<Resource>)> for Observed {
    fn from_iter<Found: IntoIterator<Item = (ResourceKey, Observation<Resource>)>>(found: Found) -> Self { Self(found.into_iter().collect()) }
}

#[derive(Debug, Clone)]
struct Place {
    networks: Arc<dyn Networks>,
    spec: NetworkSpec,
}

#[derive(Debug, Clone)]
pub struct Topology {
    places: BTreeMap<String, Place>,
    machines: BTreeMap<String, Machine>,
}

// --- [DECLARATIONS]

#[async_trait]
trait Wanted: Send + Sync {
    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError>;

    fn action(&self, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError>;

    fn is_absent(&self, found: Option<&Observation<Resource>>) -> bool;

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError>;
}

struct Declared<'topology, T, Request> {
    key: &'topology ResourceKey,
    supplier: &'topology dyn Supplier<T>,
    source: &'topology Source,
    owner: Uuid,
    request: Request,
    is_known: bool,
}

impl<T: TryFrom<Resource>, Request> Declared<'_, T, Request> {
    fn typed(found: Option<&Observation<Resource>>) -> Option<Observation<T>> { found.and_then(|found| T::try_from(found.observed.clone()).ok().map(|observed| found.clone().map(|_| observed))) }
}

#[async_trait]
impl<'topology, T, Request> Wanted for Declared<'topology, T, Request>
where
    T: zirbana_accounts::Resource<Request<'topology> = Request, Change<'topology> = Request> + TryFrom<Resource>,
    Request: Clone + Send + Sync,
    Resource: From<T>,
{
    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError> {
        let found = match self.source {
            Source::Create => self.supplier.recover(&self.request, self.owner).await?,
            Source::Read(id) | Source::Adopt(id) => self.supplier.find(Lookup::Id(id)).await?,
        };
        let is_unmarked = matches!(self.source, Source::Adopt(_)) && !self.supplier.marks();
        Ok(found.map(|found| Observation { owner: found.owner.clone().or_else(|| is_unmarked.then_some(Owner::Request(self.owner))), ..found.map(Resource::from) }))
    }

    fn action(&self, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError> {
        let provider = self.supplier.provider();
        let refused = |refusal: Refusal| Err(provider.refuse(self.key, refusal));
        let Some(found) = Self::typed(found) else { return if *self.source == Source::Create { Ok(Some(Action::Create)) } else { refused(Refusal::Absent) } };
        match (T::compare(&found, &self.request, provider), self.source) {
            (_, Source::Adopt(_)) if found.owner.is_none() => Ok(Some(Action::Adopt)),
            (Standing::Differs, _) if self.key.part == Part::Firewall && found.owner.is_none() => Ok(Some(Action::Create)),
            (Standing::Refused(refusal), _) => refused(refusal),
            (standing, Source::Create | Source::Adopt(_)) if !(found.is_owned_by(self.owner) || standing == Standing::Settled && found.owner.is_none()) => refused(Refusal::Foreign),
            _ if let Some(reason) = &found.failure => Err(ProviderError::sdk(provider, "provide a network resource")(format!("{} has failed: {reason}", self.key))),
            (Standing::Settled, _) if self.is_known => Ok(None),
            (Standing::Settled | Standing::Differs, Source::Read(_)) => refused(Refusal::Foreign),
            (Standing::Settled | Standing::Differs | Standing::Underway, _) => Ok(Some(Action::Update)),
        }
    }

    fn is_absent(&self, found: Option<&Observation<Resource>>) -> bool {
        let is_kept = |held: Observation<T>| matches!(self.source, Source::Read(_)) || !held.is_owned_by(self.owner) || T::removal(&held) == Standing::Settled;
        Self::typed(found).is_none_or(is_kept)
    }

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        let provider = self.supplier.provider();
        (self.is_known || action == Action::Remove).ok_or_else(|| provider.refuse(self.key, UNRESOLVED))?;
        let Some(found) = Self::typed(found).filter(|_| action != Action::Create) else { return self.supplier.create(self.request.clone(), self.owner).await };
        let standing = if action == Action::Remove { T::removal(&found) } else { T::compare(&found, &self.request, provider) };
        let operation = match (action, standing) {
            (Action::Adopt, _) => self.supplier.mark(&found, self.owner).await?,
            (_, Standing::Refused(refusal)) => return Err(provider.refuse(self.key, refusal)),
            (_, Standing::Settled | Standing::Underway) => None,
            (Action::Remove, Standing::Differs) => self.supplier.delete(&found, request).await?,
            (_, Standing::Differs) => self.supplier.apply(&found, &self.request, request).await?,
        };
        Ok(Submission::new(&found.identity.id, operation))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology {
    pub fn new(networks: impl IntoIterator<Item = (String, Arc<dyn Networks>, NetworkSpec)>, machines: BTreeMap<String, Machine>) -> Result<Self, ProviderError> {
        let topology = Self { places: networks.into_iter().map(|(name, supplier, spec)| (name, Place { networks: supplier, spec })).collect(), machines };
        for (name, Place { networks: supplier, spec }) in &topology.places {
            let refused = |part: Part, refusal: Refusal| supplier.provider().refuse(format_args!("{part} of {name}"), refusal);
            supplier.check(spec)?;
            for (prefix, subnet) in &spec.subnets {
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
                let is_apart = spec.ranges().cartesian_product(remote.spec.ranges()).all(|(local, other)| !local.contains(other) && !other.contains(local));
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
        let Place { networks, spec } = self.places.get(network)?;
        let peers = self.peers(network).filter(|_| networks.admits() < Reach::Peers).filter_map(|peer| self.places.get(peer)).map(|remote| &remote.spec);
        let inside = (networks.admits() < Reach::Network).then_some(spec).into_iter().chain(peers).flat_map(NetworkSpec::ranges).copied().collect_vec();
        let private = IpNet::aggregate(&inside).into_iter().map(|source| IngressRule { protocol: Protocol::Any, source });
        Some(spec.ingress.as_ref()?.iter().copied().chain(private).map(|rule| IngressRule { source: rule.source.trunc(), ..rule }).collect())
    }

    #[must_use]
    pub fn keys(&self) -> BTreeSet<ResourceKey> {
        let parts = |(name, Place { spec, .. }): (&String, &Place)| {
            let subnets = spec.subnets.iter().flat_map(|(prefix, subnet)| {
                let table = self.routes(name, *prefix).next().map(|_| Part::RouteTable(*prefix));
                let forwarding = subnet.routes.values().flatten().cloned().map(Part::IpForwarding);
                [Some(Part::Subnet(*prefix)), subnet.nat.as_ref().map(|_| Part::NatGateway(*prefix)), table].into_iter().flatten().chain(forwarding)
            });
            let ingress = spec.ingress.iter().flat_map(|_| [Part::Firewall, Part::Ingress]);
            let parts = iter::once(Part::Network).chain(ingress).chain(self.peers(name).cloned().map(Part::Peering)).chain(subnets);
            parts.map(|part| ResourceKey { part, network: name.clone() }).collect_vec()
        };
        self.places.iter().flat_map(parts).collect()
    }

    #[must_use]
    pub fn dependencies(&self, key: &ResourceKey) -> BTreeSet<ResourceKey> {
        let network = &key.network;
        let spec = self.places.get(network).map(|place| &place.spec);
        let firewall = || spec.and_then(|spec| spec.ingress.as_ref()).map(|_| Part::Firewall);
        let (local, remote) = match &key.part {
            Part::Network => return BTreeSet::new(),
            Part::Subnet(_) => (Vec::new(), None),
            Part::Firewall => (spec.into_iter().flat_map(|spec| spec.subnets.keys().copied().map(Part::Subnet)).collect(), None),
            Part::Ingress => (vec![Part::Firewall], None),
            Part::NatGateway(prefix) => (vec![Part::Subnet(self.uplink(network, *prefix))], None),
            Part::Peering(peer) => (Vec::new(), Some((peer, (network < peer).then(|| Part::Peering(network.clone()))))),
            Part::IpForwarding(machine) => (self.home(network, machine).map(Part::Subnet).into_iter().collect(), None),
            Part::RouteTable(prefix) => (iter::once(Part::Subnet(*prefix)).chain(firewall()).chain(self.routes(network, *prefix).filter_map(|(_, via)| via)).collect(), None),
        };
        let remote = remote.into_iter().flat_map(|(peer, opener)| opener.into_iter().chain([Part::Network]).map(|part| ResourceKey { part, network: peer.clone() }));
        local.into_iter().chain([Part::Network]).map(|part| ResourceKey { part, network: network.clone() }).chain(remote).collect()
    }

    fn routes(&self, network: &str, prefix: IpNet) -> impl Iterator<Item = (IpNet, Option<Part>)> + use<> {
        let place = self.places.get(network);
        let subnet = place.and_then(|place| place.spec.subnets.get(&prefix));
        let stated = subnet.into_iter().flat_map(|subnet| &subnet.routes).map(|(destination, via)| (*destination, via.clone().map(Part::IpForwarding)));
        let translated = subnet.filter(|subnet| subnet.nat.is_some()).map(|_| (INTERNET[0], Some(Part::NatGateway(prefix))));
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

    async fn read(&self, key: &ResourceKey, observed: &Observed) -> Result<Option<Observation<Resource>>, ProviderError> {
        let of = |part| ResourceKey { part, network: key.network.clone() };
        if key.part == Part::Ingress {
            return Ok(observed.get(&of(Part::Firewall)).cloned());
        }
        let (Some(wanted), Some(Place { networks, spec })) = (self.wanted(key, observed), self.places.get(&key.network)) else { return Ok(None) };
        let Some(found) = wanted.read().await? else { return Ok(None) };
        let is_located = matches!(&key.part, Part::Subnet(prefix) if spec.subnets.get(prefix).is_some_and(|subnet| subnet.location.is_some()));
        let is_placed = is_located || networks.location().contains(networks.provider(), &found.location);
        is_placed.ok_or_else(|| networks.provider().refuse(key, "it is outside the selected region or zone"))?;
        let network = observed.get(&of(Part::Network)).map(|network| &network.identity.id);
        let is_elsewhere = found.observed.try_as_subnet_ref().is_some_and(|subnet| Some(&subnet.network) != network);
        Ok((!is_elsewhere).then_some(found))
    }

    // --- [CHANGES]

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let stated = self.keys().into_iter().filter(|key| key.network == network);
        stated.filter_map(|key| self.action(&key, observed).map(|action| Some((key, action?))).transpose()).collect()
    }

    pub(crate) fn action(&self, key: &ResourceKey, observed: &Observed) -> Result<Option<Action>, ProviderError> {
        match (self.wanted(key, observed), observed.get(key)) {
            (_, found) if key.part == Part::Ingress && found.is_none_or(|found| found.owner.is_none()) => Ok(None),
            (Some(wanted), found) => wanted.action(found),
            (None, _) => Ok(Some(Action::Create)),
        }
    }

    pub(crate) fn is_absent(&self, key: &ResourceKey, observed: &Observed) -> bool { self.wanted(key, observed).is_none_or(|wanted| wanted.is_absent(observed.get(key))) }

    pub(crate) async fn send(&self, key: &ResourceKey, action: Action, observed: &Observed, request: Uuid) -> Result<Submission, ProviderError> {
        match (self.wanted(key, observed), self.provider(&key.network)) {
            (Some(wanted), _) => wanted.send(action, observed.get(key), Uuid::new_v5(&request, format!("{action} {key}").as_bytes())).await,
            (None, Some(provider)) => Err(provider.refuse(key, UNRESOLVED)),
            (None, None) => Ok(Submission { id: None, operation: None }),
        }
    }

    pub(crate) fn supplier(&self, network: &str) -> Option<&dyn Networks> { self.places.get(network).map(|place| &*place.networks) }

    pub async fn reconcile(&self, previous: Option<&Self>, within: Duration) -> Result<Observed, ProviderError> {
        let stated = previous.map_or_else(|| self.clone(), |previous| self.succeeding(previous));
        let kept = stated.keys();
        let dropped = previous.into_iter().flat_map(Self::keys).filter(|key| !kept.contains(key) && key.part != Part::Ingress).collect_vec();
        let leaving = OptionFuture::from(previous.map(|previous| previous.observe(dropped.clone())));
        let (observed, leaving) = join(stated.observe(kept.clone()), leaving).await;
        let (observed, leaving) = (observed?, leaving.transpose()?);
        let is_held = |key: &ResourceKey| previous.zip(leaving.as_ref()).is_some_and(|(previous, leaving)| !previous.is_absent(key, leaving));
        let dropped = dropped.into_iter().filter(is_held).collect::<BTreeSet<_>>();
        let pending = kept.iter().filter_map(|key| stated.action(key, &observed).map(|action| action.map(|_| key.clone())).transpose()).collect::<Result<BTreeSet<_>, _>>()?;
        if pending.is_empty() && dropped.is_empty() {
            return Ok(self.keys().into_iter().filter_map(|key| observed.get(&key).cloned().map(|found| (key, found))).collect());
        }
        let within = Some(SignedDuration::try_from(within).unwrap_or(SignedDuration::MAX));
        let change = |address: &ResourceKey, action, reason, dependencies| Change { address: address.clone(), action, reason, work: (), dependencies, recorded: false, within, .. };
        let changed = pending.iter().map(|key| change(key, Action::Update, Reason::Requested, &stated.dependencies(key) & &pending));
        let removed = dropped.iter().map(|key| {
            let users = dropped.iter().filter(|user| previous.is_some_and(|previous| previous.dependencies(user).contains(key)));
            change(key, Action::Remove, Reason::Undeclared, users.chain(&pending).cloned().collect())
        });
        let converge = async |step: &mut Step<'_, ResourceKey, _>, ()| {
            let earlier = previous.filter(|_| step.change.action == Action::Remove);
            let (topology, goal) = earlier.map_or((&stated, Goal::Stated), |earlier| (earlier, Goal::Absent));
            if let Some(group) = Group::new(topology, [step.change.address.clone()], goal) {
                let held = group.recorded(None, step.request.id);
                match goal {
                    Goal::Absent => step.remove(&group as &dyn Supplier<Members>, &held).await?,
                    Goal::Stated | Goal::Usable => drop(step.change(&group as &dyn Supplier<Members>, &held, (), None).await?),
                }
            }
            Ok::<_, Failure<ResourceKey, ProviderError>>(Outputs::default())
        };
        let described = |address: &ResourceKey, fault: String| {
            let provider = stated.places.get(&address.network).or_else(|| previous?.places.get(&address.network)).map(|place| place.networks.provider());
            provider.map(|provider| ProviderError::sdk(provider, "reconcile the networks")(format!("{address} {fault}")).unconfirmed())
        };
        let failure = |(address, failure)| match failure {
            Failure::Effect(error) => Some(error),
            Failure::Change(ChangeError { fault, .. }) => described(&address, fault.to_string()),
        };
        let run = Run { limit: NonZero::<usize>::MAX, stop: CancellationToken::new(), .. };
        let failed = match Graph::new(changed.chain(removed), []) {
            Ok(graph) => graph.execute(&run, converge).await.failed.into_iter().find_map(failure),
            Err(invalid) => pending.first().or(dropped.first()).and_then(|address| described(address, invalid.to_string())),
        };
        failed.map_or(Ok(()), Err)?;
        self.observe(self.keys()).await
    }

    fn succeeding(&self, previous: &Self) -> Self {
        let spec = |name: &String, spec: &NetworkSpec| {
            let earlier = previous.places.get(name).map(|place| &place.spec);
            let withdrawn = |(prefix, subnet): (&IpNet, &SubnetSpec)| {
                let stated = self.routes(name, *prefix).map(|(destination, _)| destination).collect::<BTreeSet<_>>();
                let dropped = previous.routes(name, *prefix).filter(|(destination, _)| !stated.is_empty() && !stated.contains(destination)).map(|(destination, _)| (destination, None));
                (*prefix, SubnetSpec { routes: dropped.chain(subnet.routes.clone()).collect(), ..subnet.clone() })
            };
            let closed = || earlier.and_then(|earlier| earlier.ingress.as_ref()).map(|_| BTreeSet::new());
            NetworkSpec { subnets: spec.subnets.iter().map(withdrawn).collect(), ingress: spec.ingress.clone().or_else(closed), ..spec.clone() }
        };
        let places = self.places.iter().map(|(name, place)| (name.clone(), Place { networks: Arc::clone(&place.networks), spec: spec(name, &place.spec) }));
        Self { places: places.collect(), machines: self.machines.clone() }
    }

    // --- [DECLARATIONS]

    fn wanted<'topology>(&'topology self, key: &'topology ResourceKey, observed: &'topology Observed) -> Option<Box<dyn Wanted + 'topology>> {
        let Place { networks, spec } = self.places.get(&key.network)?;
        let networks = &**networks;
        let native = |part: Part| observed.get(&ResourceKey { part, network: key.network.clone() });
        let network = || native(Part::Network).map(|network| network.identity.id.as_str());
        let subnet = |prefix: IpNet| native(Part::Subnet(prefix)).map(|found| found.identity.id.as_str());
        let stated = |prefix| spec.subnets.get(prefix);
        let derived = |part: &Part| Uuid::new_v5(&spec.owner, part.to_string().as_bytes());
        let (own, created) = (derived(&key.part), &Source::Create);
        Some(match &key.part {
            Part::Network => Box::new(Declared::<Network, _> { key, supplier: networks, source: &spec.source, owner: spec.owner, request: spec, is_known: true }),
            Part::Subnet(prefix) => {
                let SubnetSpec { source, location, .. } = stated(prefix)?;
                Box::new(Declared::<Subnet, _> {
                    key,
                    supplier: networks,
                    source,
                    owner: own,
                    request: Segment { network: network()?, prefix: *prefix, location: location.as_deref() },
                    is_known: true,
                })
            }
            Part::Firewall | Part::Ingress => {
                let is_private = |prefix: &IpNet| self.routes(&key.network, *prefix).any(|(destination, via)| destination == INTERNET[0] && via.is_some());
                let subnets = spec.subnets.keys().filter_map(|prefix| Some((*prefix, subnet(*prefix)?))).collect::<BTreeMap<_, _>>();
                let is_whole = subnets.len() == spec.subnets.len();
                let private = spec.subnets.keys().copied().filter(is_private).collect();
                let request = Perimeter { network: network()?, subnets, private, ingress: self.ingress(&key.network).unwrap_or_default(), closes: key.part == Part::Ingress };
                Box::new(Declared::<Firewall, _> { key, supplier: networks, source: created, owner: derived(&Part::Firewall), request, is_known: is_whole })
            }
            Part::NatGateway(prefix) => {
                let NatSpec { source, size, addresses, timeouts, .. } = stated(prefix)?.nat.as_ref()?;
                let request = Translation { network: network()?, subnet: subnet(self.uplink(&key.network, *prefix))?, size: *size, addresses, timeouts: *timeouts };
                Box::new(Declared::<NatGateway, _> { key, supplier: networks.nat_gateways()?, source, owner: own, request, is_known: true })
            }
            Part::Peering(remote) => {
                let (peer, other) = (observed.get(&ResourceKey { part: Part::Network, network: remote.clone() })?, self.places.get(remote)?.spec.owner);
                let owner = Uuid::new_v5(&spec.owner.min(other), spec.owner.max(other).as_bytes());
                let request = Connection { network: network()?, remote: &peer.identity.id, peer: peer.observed.try_as_network_ref()?, accepts: key.network < *remote };
                Box::new(Declared::<Peering, _> { key, supplier: networks, source: created, owner, request, is_known: true })
            }
            Part::IpForwarding(machine) => {
                let request = Forwarder { network: network()?, subnet: subnet(self.home(&key.network, machine)?)?, machine: self.machines.get(machine)? };
                Box::new(Declared::<IpForwarding, _> { key, supplier: networks, source: created, owner: own, request, is_known: true })
            }
            Part::RouteTable(prefix) => {
                let hops = self.routes(&key.network, *prefix).map(|(destination, via)| (destination, via.map(|via| next_hop(native(via)?, destination)))).collect_vec();
                let is_led = hops.iter().all(|(_, hop)| *hop != Some(None));
                let members = stated(prefix)?.machines.iter().filter_map(|machine| self.machines.get(machine)).collect();
                let request = Routing { network: network()?, subnet: subnet(*prefix)?, routes: hops.into_iter().map(|(destination, hop)| (destination, hop.flatten())).collect(), members };
                Box::new(Declared::<RouteTable, _> { key, supplier: networks, source: created, owner: own, request, is_known: is_led })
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
