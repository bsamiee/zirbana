use core::{error::Error, iter, mem::discriminant, net::Ipv4Addr, num::NonZero, ptr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use derive_more::{Deref, DerefMut};
use futures::future::{join, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{CONCURRENT_READS, Comparison, Difference, Holder, Lookup, Observation, Owner, ProviderError, Records, Refusal, Submission, Supplier, SyncStatus, is_same};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::{Run, Step};
use zirbana_provisioning::graph::{Action, Change, Graph, Interruption, Reason};
use zirbana_provisioning::outputs::Outputs;

use crate::group::{Goal, Group, Members};
use crate::networks::Networks;
use crate::resources::{
    Firewall, FirewallRequest, IngressRule, IpForwarding, IpForwardingRequest, Machine, NatGateway, NatGatewayRequest, Network, NetworkCapabilities, NextHop, Occupant, Peering, PeeringRequest,
    Protocol, Reach, Resource, RouteTable, RouteTableRequest, Subnet, SubnetRequest, TimeoutSeconds, overlap,
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    #[default]
    Create,
    Read(String),
    Adopt {
        id: String,
        mark: Option<Uuid>,
    },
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

impl NetworkSpec {
    fn ranges(&self) -> impl Iterator<Item = &IpNet> + Clone { self.prefixes.iter().chain(self.subnets.keys()) }

    fn subnet_of(&self, machine: &str) -> Option<IpNet> { self.subnets.iter().filter(|(_, subnet)| subnet.machines.contains(machine)).map(|(prefix, _)| *prefix).exactly_one().ok() }

    fn uplink(&self, prefix: IpNet) -> IpNet { self.subnets.get(&prefix).and_then(|subnet| subnet.nat.as_ref()?.uplink).unwrap_or(prefix) }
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{part} of {network}")]
pub struct ResourceKey {
    pub part: Part,
    pub network: String,
}

impl ResourceKey {
    pub(crate) fn beside(&self, part: Part) -> Self { Self { part, network: self.network.clone() } }

    #[must_use]
    pub fn interruption(&self, provider: zirbana_accounts::Provider, action: Action, observed: &Observed) -> Interruption {
        let interrupts = match action {
            Action::Keep | Action::Check | Action::Read | Action::Adopt => false,
            Action::Replace | Action::Remove => true,
            Action::Create | Action::Update | Action::Run => match &self.part {
                Part::Network | Part::Subnet(_) => false,
                Part::NatGateway(prefix) | Part::RouteTable(prefix) => action != Action::Create || observed.contains_key(&self.beside(Part::Subnet(*prefix))),
                Part::Peering(_) | Part::IpForwarding(_) => action != Action::Create,
                Part::Firewall => !matches!(provider, zirbana_accounts::Provider::Aws | zirbana_accounts::Provider::Google) && observed.contains_key(&self.beside(Part::Network)),
                Part::Ingress => provider != zirbana_accounts::Provider::Azure,
            },
        };
        if interrupts { Interruption::Connections } else { Interruption::None }
    }

    pub(crate) fn removal_keys(&self) -> impl Iterator<Item = Self> + use<> {
        let enclosed = match self.part {
            Part::Network => Some(Part::Firewall),
            Part::Subnet(prefix) => Some(Part::RouteTable(prefix)),
            _ => None,
        };
        enclosed.map(|part| self.beside(part)).into_iter().chain([self.clone()])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, strum::EnumTryAs, schemars::JsonSchema)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Deref, DerefMut, schemars::JsonSchema)]
#[serde(transparent)]
#[schemars(with = "Vec<(ResourceKey, Observation<Resource>)>")]
pub struct Observed(#[serde_as(as = "Vec<(_, _)>")] pub(crate) BTreeMap<ResourceKey, Observation<Resource>>);

#[derive(Debug, Clone)]
struct NetworkDeclaration {
    supplier: Arc<dyn Networks>,
    spec: NetworkSpec,
    closes: bool,
}

impl NetworkDeclaration {
    fn capabilities(&self) -> NetworkCapabilities { Supplier::<Network>::capabilities(&*self.supplier) }
}

// --- [DECLARATIONS]

#[async_trait]
pub(crate) trait ResourcePlan: Send + Sync {
    fn ownership_key(&self) -> (usize, Source, Uuid);

    fn needs(&self) -> BTreeSet<ResourceKey>;

    async fn read(&self, known: Option<&Observation<Resource>>) -> Result<Option<Observation<Resource>>, ProviderError>;

    fn compare(&self, goal: Goal, found: Option<&Observation<Resource>>) -> (Option<Action>, Comparison);

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError>;
}

struct PlannedResource<'topology, T, Request> {
    key: &'topology ResourceKey,
    supplier: &'topology dyn Supplier<T>,
    source: &'topology Source,
    owner: Uuid,
    needs: BTreeSet<ResourceKey>,
    request: Option<Request>,
    is_whole: bool,
    is_located: bool,
}

impl<T: TryFrom<Resource>, Request> PlannedResource<'_, T, Request> {
    fn resolved_request(&self) -> Option<&Request> { self.request.as_ref().filter(|_| self.is_whole) }

    fn typed(found: Option<&Observation<Resource>>) -> Option<Observation<T>> {
        let found = found?.clone();
        Some(Observation { observed: T::try_from(found.observed).ok()?, ..found })
    }
}

#[async_trait]
impl<'topology, T, Request> ResourcePlan for PlannedResource<'topology, T, Request>
where
    T: zirbana_accounts::Resource<Request<'topology> = Request, Change<'topology> = Request> + TryFrom<Resource>,
    Request: Clone + Send + Sync,
    Resource: From<T>,
{
    fn ownership_key(&self) -> (usize, Source, Uuid) { (ptr::from_ref(self.supplier).cast::<()>().addr(), self.source.clone(), self.owner) }

    fn needs(&self) -> BTreeSet<ResourceKey> { self.needs.clone() }

    async fn read(&self, known: Option<&Observation<Resource>>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let cached = Self::typed(known);
        let found = match (self.source, &self.request) {
            (Source::Read(id) | Source::Adopt { id, .. }, _) if cached.as_ref().is_some_and(|object| is_same(self.supplier.provider(), &object.identity.id, id)) => cached,
            (Source::Create, _) if self.key.part == Part::Network && cached.as_ref().is_some_and(|object| object.is_owned_by(self.owner)) => cached,
            (Source::Create, Some(request)) => self.supplier.find_order(request, self.owner).await?,
            (Source::Create, None) => self.supplier.find(Lookup::Owner(self.owner)).await?,
            (Source::Read(id) | Source::Adopt { id, .. }, _) => self.supplier.find(Lookup::Id(id)).await?,
        };
        let is_placed = self.is_located || found.as_ref().is_none_or(|found| self.supplier.location().contains(self.supplier.provider(), &found.location));
        is_placed.ok_or_else(|| self.supplier.provider().refuse(self.key, "it is outside the selected region or zone"))?;
        Ok(found.map(|native| native.map(Resource::from)))
    }

    fn compare(&self, goal: Goal, found: Option<&Observation<Resource>>) -> (Option<Action>, Comparison) {
        let Some(native) = Self::typed(found) else {
            let status = match (goal, self.source) {
                (Goal::Absent, _) => return (None, Comparison::default()),
                (_, Source::Create) => SyncStatus::OutOfSync,
                (_, Source::Read(_) | Source::Adopt { .. }) => SyncStatus::Refused(Refusal::Absent),
            };
            return ((status == SyncStatus::OutOfSync).then_some(Action::Create), Comparison::of(status, Difference::new("resource", true, false)));
        };
        let holder = || self.supplier.holder(&native, &Records { requests: [self.owner].into(), ..Records::default() }, None);
        if goal == Goal::Absent {
            let owned = match self.source {
                Source::Create => holder() == Holder::Project,
                Source::Adopt { .. } => self.supplier.owns(&native, Some(self.owner)),
                Source::Read(_) => false,
            };
            let status = if owned { T::removal(&native) } else { SyncStatus::Synced };
            return ((status != SyncStatus::Synced).then_some(Action::Remove), Comparison::of(status, Difference::new("resource", false, true)));
        }
        let mut comparison =
            self.resolved_request().map_or_else(|| Comparison::of(SyncStatus::OutOfSync, Difference::new("dependencies", true, false)), |request| self.supplier.compare(&native, request));
        if let Some(reason) = &native.failure {
            comparison.refusal = Some(Refusal::State("the supplier reported a failure"));
            comparison.differences.push(Difference::new("failure", None::<String>, reason));
        }
        let status = comparison.status();
        if matches!(status, SyncStatus::Refused(_)) {
            return (None, comparison);
        }
        if comparison.is_changing && comparison.differences.is_empty() {
            comparison.differences.push(Difference::new("ready", true, false));
        }
        let update = (status != SyncStatus::Synced).then_some(Action::Update);
        let decision = match self.source {
            Source::Adopt { mark, .. } => match self.supplier.adoption(&native, self.owner, *mark) {
                SyncStatus::OutOfSync => Ok(Some(Action::Adopt)),
                SyncStatus::Refused(reason) => Err(reason),
                SyncStatus::Synced | SyncStatus::Progressing => Ok(update),
            },
            Source::Read(_) if self.supplier.marks() && holder() == Holder::Project => Ok(Some(Action::Read)),
            Source::Read(_) if status == SyncStatus::OutOfSync && self.resolved_request().is_some() => Err(Refusal::Foreign),
            Source::Read(_) => Ok(update),
            Source::Create => match holder() {
                Holder::Project => Ok(update),
                Holder::Unrecorded if !self.is_whole => Ok(Some(Action::Create)),
                Holder::Nobody | Holder::Unrecorded if matches!(self.key.part, Part::Firewall | Part::IpForwarding(_)) => Ok(update.map(|_| Action::Create)),
                Holder::Nobody | Holder::Unrecorded
                    if status == SyncStatus::Synced && (!matches!(self.key.part, Part::Network | Part::Subnet(_) | Part::NatGateway(_)) || T::removal(&native) == SyncStatus::Synced) =>
                    Ok(None),
                _ => Err(Refusal::Foreign),
            },
        };
        match decision {
            Ok(Some(action @ (Action::Adopt | Action::Read))) => {
                comparison.differences.push(Difference::new("owner", (action == Action::Adopt).then_some(self.owner), native.owner));
                (Some(action), comparison)
            }
            Ok(action) => (action, comparison),
            Err(reason) => {
                comparison.differences.push(Difference::new("owner", self.owner, native.owner));
                (None, Comparison { refusal: Some(reason), ..comparison })
            }
        }
    }

    async fn send(&self, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        let native = Self::typed(found);
        let operation = match (action, &native, self.resolved_request()) {
            (Action::Create, None, Some(order)) => return self.supplier.create(order.clone(), self.owner).await,
            (Action::Create | Action::Update, Some(resource), Some(order)) => return self.supplier.change_observed(resource, self.owner, order, request).await,
            (Action::Create | Action::Update, _, None) => return Err(self.supplier.provider().refuse(self.key, Refusal::State("a resource it refers to does not exist yet"))),
            (Action::Adopt, Some(resource), _) => self.supplier.mark(resource, self.owner).await?,
            (Action::Read, Some(resource), _) => self.supplier.mark(resource, Owner::NOBODY).await?,
            (Action::Remove, Some(resource), _) => return self.supplier.remove_observed(resource, self.owner, request).await,
            _ => None,
        };
        Ok(Submission { id: native.map(|resource| resource.identity.id), operation })
    }
}

// --- [TOPOLOGY]

#[derive(Debug, Clone, Default)]
pub struct Topology {
    declarations: BTreeMap<String, NetworkDeclaration>,
    machines: BTreeMap<String, Machine>,
}

impl Topology {
    pub fn new(networks: impl IntoIterator<Item = (String, Arc<dyn Networks>, NetworkSpec)>, machines: BTreeMap<String, Machine>) -> Result<Self, ProviderError> {
        let topology = Self { declarations: networks.into_iter().map(|(name, supplier, spec)| (name, NetworkDeclaration { supplier, spec, closes: false })).collect(), machines };
        let owner_counts = topology.declarations.values().counts_by(|declaration| declaration.spec.owner);
        for (name, declaration) in &topology.declarations {
            let NetworkDeclaration { supplier, spec, .. } = declaration;
            let refused = |part: Part, refusal: Refusal| supplier.provider().refuse(format_args!("{part} of {name}"), refusal);
            supplier.check(spec)?;
            (owner_counts.get(&spec.owner) == Some(&1)).ok_or_else(|| refused(Part::Network, Refusal::Invalid("each network needs an owner of its own, by which it is found again")))?;
            (!spec.ipv6 || declaration.capabilities().assigns_ipv6).ok_or_else(|| refused(Part::Network, Refusal::Unsupported("the provider assigns no IPv6 range to a network")))?;
            for (prefix, subnet) in &spec.subnets {
                (!subnet.ipv6 || spec.ipv6).ok_or_else(|| refused(Part::Subnet(*prefix), Refusal::Invalid("its network needs an IPv6 range too")))?;
                let is_inside = subnet.source != Source::Create || spec.prefixes.is_empty() || spec.prefixes.iter().any(|range| range.contains(prefix));
                is_inside.ok_or_else(|| refused(Part::Subnet(*prefix), Refusal::Invalid("a new subnet lies inside the ranges of its network")))?;
                let is_distinct = topology.routes(name, *prefix).iter().map(|(destination, _)| destination).all_unique();
                is_distinct.ok_or_else(|| refused(Part::RouteTable(*prefix), Refusal::Invalid("two routes have one destination")))?;
                spec.subnets.contains_key(&spec.uplink(*prefix)).ok_or_else(|| refused(Part::NatGateway(*prefix), Refusal::Invalid("its uplink must be a subnet of the network")))?;
                let without_subnet = subnet.routes.values().flatten().find(|machine| spec.subnet_of(machine).is_none());
                without_subnet.map_or(Ok(()), |machine| Err(refused(Part::IpForwarding(machine.clone()), Refusal::Invalid("the machine must belong to one subnet of the network"))))?;
            }
            for peer in &spec.peers {
                let remote = topology.declarations.get(peer).filter(|remote| peer != name && remote.supplier.provider() == supplier.provider());
                let remote = remote.ok_or_else(|| refused(Part::Peering(peer.clone()), Refusal::Invalid("a peering connects two networks of the topology at one provider")))?;
                let is_apart = spec.ranges().cartesian_product(remote.spec.ranges()).all(|(local, other)| !overlap(local, other));
                is_apart.ok_or_else(|| refused(Part::Peering(peer.clone()), Refusal::Invalid("the ranges of peered networks overlap")))?;
            }
        }
        Ok(topology)
    }

    // --- [NETWORKS]

    #[must_use]
    pub fn supplier(&self, network: &str) -> Option<&dyn Networks> { self.declarations.get(network).map(|place| &*place.supplier) }

    #[must_use]
    pub fn ingress(&self, network: &str) -> Option<BTreeSet<IngressRule>> {
        let stated = self.declarations.get(network)?.spec.ingress.as_ref()?;
        Some(stated.iter().map(|rule| IngressRule { source: rule.source.trunc(), ..*rule }).chain(self.internal_ingress(network)).collect())
    }

    fn internal_ingress(&self, network: &str) -> impl Iterator<Item = IngressRule> + use<> {
        let place = self.declarations.get(network);
        let is_missing = |reach: Reach| place.is_some_and(|place| place.capabilities().admits < reach);
        let peers = self.peers(network).filter(|_| is_missing(Reach::Peers)).map(|(_, peer)| peer);
        let ranges = place.filter(|_| is_missing(Reach::Network)).into_iter().chain(peers).flat_map(|place| place.spec.ranges()).copied().collect_vec();
        IpNet::aggregate(&ranges).into_iter().map(|source| IngressRule { protocol: Protocol::Any, source })
    }

    #[must_use]
    pub fn keys(&self) -> BTreeSet<ResourceKey> {
        self.declarations
            .iter()
            .flat_map(|(name, NetworkDeclaration { spec, closes, .. })| {
                let subnets = spec.subnets.iter().flat_map(move |(prefix, subnet)| {
                    let table = (!self.routes(name, *prefix).is_empty()).then_some(Part::RouteTable(*prefix));
                    let forwarding = subnet.routes.values().flatten().cloned().map(Part::IpForwarding);
                    [Some(Part::Subnet(*prefix)), subnet.nat.as_ref().map(|_| Part::NatGateway(*prefix)), table].into_iter().flatten().chain(forwarding)
                });
                let ingress = spec.ingress.iter().map(|_| Part::Firewall).chain((spec.ingress.is_some() || *closes).then_some(Part::Ingress));
                let parts = iter::once(Part::Network).chain(ingress).chain(self.peers(name).map(|(peer, _)| Part::Peering(peer.clone()))).chain(subnets);
                parts.map(move |part| ResourceKey { part, network: name.clone() })
            })
            .collect()
    }

    #[must_use]
    pub fn dependencies(&self, key: &ResourceKey) -> BTreeSet<ResourceKey> {
        let empty = Observed::default();
        self.plan(key, &empty).map_or_default(|wanted| wanted.needs())
    }

    fn routes(&self, network: &str, prefix: IpNet) -> Vec<(IpNet, Option<Part>)> {
        let Some((place, subnet)) = self.declarations.get(network).and_then(|place| Some((place, place.spec.subnets.get(&prefix)?))) else { return Vec::new() };
        let capabilities = place.capabilities();
        let stated = subnet.routes.iter().map(|(destination, via)| (*destination, via.clone().map(Part::IpForwarding)));
        let gateway = subnet.nat.as_ref().map(|_| Some(Part::NatGateway(prefix)));
        let peered = self.peers(network).filter(|_| !subnet.machines.is_empty()).flat_map(|(peer, remote)| {
            let used = remote.spec.subnets.iter().filter(|(_, neighbor)| !neighbor.machines.is_empty());
            used.map(move |(range, _)| (*range, Some(Part::Peering(peer.clone()))))
        });
        let public = place.spec.ingress.iter().filter(|_| subnet.nat.is_none()).flat_map(|_| capabilities.internet_routes(prefix, subnet.ipv6, subnet.routes.keys().copied()));
        capabilities.routes(stated.chain(public.map(|at| (at, Some(Part::Firewall)))), gateway, peered).collect()
    }

    fn peers(&self, network: &str) -> impl Iterator<Item = (&String, &NetworkDeclaration)> {
        let stated = self.declarations.get(network).map(|place| &place.spec.peers);
        self.declarations.iter().filter(move |(name, place)| place.spec.peers.contains(network) || stated.is_some_and(|stated| stated.contains(*name)))
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> { self.observe_with(keys, &Observed::default()).await }

    pub async fn observe_with(&self, keys: impl IntoIterator<Item = ResourceKey>, known: &Observed) -> Result<Observed, ProviderError> {
        self.observe_with_cache(Observed::default(), keys, known).await
    }

    pub(crate) async fn observe_with_cache(&self, mut observed: Observed, keys: impl IntoIterator<Item = ResourceKey>, survey: &Observed) -> Result<Observed, ProviderError> {
        let (mut waiting, mut asked) = (BTreeMap::new(), keys.into_iter().collect::<BTreeSet<_>>());
        while let Some(key) = asked.pop_first() {
            let needs = self.dependencies(&key);
            let is_read = |needed: &&ResourceKey| !waiting.contains_key(*needed) && (key.part == Part::Ingress && needed.part == Part::Firewall || !observed.contains_key(*needed));
            asked.extend(needs.iter().filter(is_read).cloned());
            waiting.insert(key, needs);
        }
        observed.retain(|key, _| !waiting.contains_key(key));
        while !waiting.is_empty() {
            let rank = waiting.iter().filter(|(_, needs)| !needs.iter().any(|key| waiting.contains_key(key))).map(|(key, _)| key.clone()).collect_vec();
            let known = &observed;
            let reads = stream::iter(rank).map(async move |key| {
                let found = self.read(&key, known, survey.get(&key)).await?;
                Ok::<_, ProviderError>((key, found))
            });
            let found = reads.buffered(CONCURRENT_READS).try_collect::<Vec<_>>().await?;
            observed.extend(found.into_iter().filter_map(|(key, found)| {
                waiting.remove(&key);
                Some((key, found?))
            }));
        }
        Ok(observed)
    }

    async fn read(&self, key: &ResourceKey, observed: &Observed, known: Option<&Observation<Resource>>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
        let is_inside = |found: &Observation<Resource>| found.observed.try_as_subnet_ref().is_none_or(|subnet| Some(&subnet.network) == network);
        match self.plan(key, observed) {
            _ if key.part == Part::Ingress => Ok(observed.get(&key.beside(Part::Firewall)).cloned()),
            Some(wanted) if key.part == Part::Network || network.is_some() => Ok(wanted.read(known).await?.filter(is_inside)),
            _ => Ok(None),
        }
    }

    // --- [CHANGES]

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let keys = self.keys().into_iter().filter(|key| key.network == network);
        Ok(self.actions(Goal::Stated, keys, observed)?.into_iter().map(|(key, action, _)| (key, action)).collect())
    }

    pub fn compare(&self, network: &str, observed: &Observed) -> impl Iterator<Item = (ResourceKey, Option<Action>, Comparison)> {
        let keys = self.keys().into_iter().filter(move |key| key.network == network);
        self.comparisons(Goal::Stated, keys, observed)
    }

    fn comparisons(&self, goal: Goal, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> impl Iterator<Item = (ResourceKey, Option<Action>, Comparison)> {
        keys.into_iter().filter_map(move |key| {
            let native = observed.get(&key);
            let (action, comparison) = match key.part {
                Part::Ingress if native.is_none_or(|native| native.owner.is_none()) => (None, Comparison::default()),
                _ => self.plan(&key, observed)?.compare(goal, native),
            };
            Some((key, action, comparison))
        })
    }

    pub(crate) fn actions(&self, goal: Goal, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> Result<Vec<(ResourceKey, Action, Comparison)>, ProviderError> {
        self.comparisons(goal, keys, observed)
            .filter_map(|(key, action, comparison)| {
                if let Some(refusal) = comparison.refusal {
                    let provider = self.supplier(&key.network)?.provider();
                    return Some(Err(match observed.get(&key).and_then(|native| native.failure.as_ref()) {
                        Some(reason) => ProviderError::sdk(provider, "provide a network resource")(format!("{key}: {reason}")),
                        None => provider.refuse(key, refusal),
                    }));
                }
                Some(Ok((key, action?, comparison)))
            })
            .collect()
    }

    fn pending(&self, observed: &Observed) -> Result<BTreeSet<ResourceKey>, ProviderError> {
        let due = self.actions(Goal::Stated, self.keys(), observed)?.into_iter().map(|(key, ..)| key).collect::<BTreeSet<_>>();
        let is_awaited = |key: &ResourceKey| match (&key.part, self.declarations.get(&key.network)) {
            (Part::IpForwarding(machine), Some(place)) => !self.machines.contains_key(machine) || place.spec.subnet_of(machine).is_none(),
            (Part::NatGateway(prefix), Some(place)) => !place.spec.subnets.contains_key(&place.spec.uplink(*prefix)),
            _ => false,
        };
        let is_due = |key: &ResourceKey| {
            let needed = self.dependencies(key);
            let is_outgrown = matches!(key.part, Part::Peering(_)) && !needed.is_disjoint(&due);
            let available = match key.part {
                Part::RouteTable(prefix) => self.routes(&key.network, prefix).into_iter().any(|(_, hop)| hop.is_none_or(|part| !is_awaited(&key.beside(part)))),
                _ => !needed.iter().chain([key]).any(is_awaited),
            };
            (is_outgrown || due.contains(key)) && available
        };
        Ok(self.keys().into_iter().filter(is_due).collect())
    }

    pub async fn removals(&self, previous: &Self, observed: &Observed) -> Result<Observed, ProviderError> {
        let (stated, empty) = (self.succeeding(previous), Observed::default());
        let claimed = stated.keys().iter().filter_map(|key| Some(stated.plan(key, &empty)?.ownership_key())).collect_vec();
        let is_left = |key: &ResourceKey| key.part != Part::Ingress && previous.plan(key, &empty).is_none_or(|left| !claimed.contains(&left.ownership_key()));
        let left = previous.keys().into_iter().filter(is_left).flat_map(|key| key.removal_keys()).filter(is_left).collect::<BTreeSet<_>>();
        let mut leaving = previous.observe(left.iter().cloned()).await?;
        let dropped = previous.actions(Goal::Absent, left, &leaving)?.into_iter().map(|(key, ..)| key).collect::<BTreeSet<_>>();
        let is_kept = |found: &Observation<Resource>| observed.values().any(|held| held.identity == found.identity && discriminant(&held.observed) == discriminant(&found.observed));
        leaving.retain(|key, found| dropped.contains(key) && !is_kept(found));
        Ok(leaving)
    }

    pub async fn reconcile(&self, previous: Option<&Self>, limit: Duration) -> Result<Observed, ProviderError> {
        let deadline = zirbana_accounts::Deadline::after(limit);
        if deadline.left().is_zero() {
            return Err(ProviderError::TimedOut);
        }
        deadline.run(self.reconcile_before(previous, deadline)).await.ok_or_else(|| ProviderError::TimedOut.unconfirmed())?
    }

    async fn reconcile_before(&self, previous: Option<&Self>, deadline: zirbana_accounts::Deadline) -> Result<Observed, ProviderError> {
        let nothing = Self::default();
        let earlier = previous.unwrap_or(&nothing);
        let mut stated = self.succeeding(earlier);
        let observed = stated.observe(stated.keys()).await?;
        let (pending, leaving) = (stated.pending(&observed)?, self.removals(earlier, &observed).await?);
        if pending.is_empty() && leaving.is_empty() {
            return Ok(observed);
        }

        let overlaps = |(key, (_, left)): &(&ResourceKey, (&ResourceKey, &Observation<Resource>))| {
            let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
            let held = left.observed.try_as_subnet_ref().filter(|held| Some(&held.network) == network);
            key.part.try_as_subnet_ref().zip(held).is_some_and(|(prefix, held)| held.prefixes.iter().any(|range| overlap(range, prefix)))
        };
        let shared = pending.iter().cartesian_product(leaving.iter()).filter(overlaps);
        let (obstructed, obstacles): (BTreeSet<_>, BTreeSet<_>) = shared.map(|(key, (held, _))| (key.clone(), held.clone())).unzip();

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

        for (network, place) in &mut stated.declarations {
            place.spec.subnets.retain(|prefix, _| !obstructed.contains(&ResourceKey { part: Part::Subnet(*prefix), network: network.clone() }));
        }
        let dropped = if obstructed.is_empty() { leaving.keys().cloned().collect() } else { obstacles };
        stated.converge(Goal::Stated, &stated.pending(&observed)?, observed, deadline.left()).await?;
        earlier.converge(Goal::Absent, &dropped, leaving, deadline.left()).await?;
        if dropped.is_empty() { stated.observe(stated.keys()).await } else { Box::pin(self.reconcile_before(previous, deadline)).await }
    }

    async fn converge(&self, goal: Goal, keys: &BTreeSet<ResourceKey>, observed: Observed, limit: Duration) -> Result<(), ProviderError> {
        let within = Some(SignedDuration::try_from(limit).unwrap_or(SignedDuration::MAX));
        let listed = if goal == Goal::Absent { observed.keys().cloned().collect() } else { keys.clone() };
        let needs = listed.iter().map(|key| (key, self.dependencies(key))).collect::<BTreeMap<_, _>>();
        let changes = needs.iter().map(|(&key, needed)| {
            let dependencies = match goal {
                Goal::Absent => needs.iter().filter(|(_, uses)| uses.contains(key)).map(|(&user, _)| (user.clone(), BTreeSet::new())).collect(),
                Goal::Stated | Goal::Usable => (needed & &listed).into_iter().map(|key| (key, BTreeSet::new())).collect(),
            };
            Change { address: key.clone(), action: Action::Update, reason: Reason::Requested, work: (), dependencies, recorded: false, within, .. }
        });
        let known = Mutex::new(observed);
        let advance = async |step: &mut Step<'_, ResourceKey, _>, ()| {
            if let Some(mut group) = Group::new(self, [step.change.address.clone()], goal) {
                group.observations = known.lock().clone();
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
        let unfinished = |key: &ResourceKey, error: Box<dyn Error + Send + Sync>| Some(ProviderError::sdk(self.supplier(&key.network)?.provider(), "reconcile the networks")(error).unconfirmed());
        let run = Run { limit: NonZero::<usize>::MAX, stop: CancellationToken::new(), .. };
        let failed = match Graph::new(changes, []) {
            Ok(graph) => graph.select(|change| keys.contains(&change.address)).0.execute(&run, advance).await.failed.into_iter().find_map(|(key, failure)| match failure {
                Failure::Effect(error) => Some(error),
                Failure::Change(error) => unfinished(&key, error.into()),
            }),
            Err(invalid) => keys.first().and_then(|key| unfinished(key, invalid.into())),
        };
        failed.map_or(Ok(()), Err)
    }

    fn succeeding(&self, earlier: &Self) -> Self {
        let declarations = self.declarations.iter().map(|(name, place)| {
            let Some((before, held)) = earlier.declarations.iter().find(|(_, held)| held.spec.owner == place.spec.owner) else { return (name.clone(), place.clone()) };
            let subnets = place.spec.subnets.iter().map(|(prefix, subnet)| {
                let stated = self.routes(name, *prefix).into_iter().map(|(destination, _)| destination).collect::<BTreeSet<_>>();
                let dropped = earlier.routes(before, *prefix).into_iter().filter(|(destination, _)| !stated.is_empty() && !stated.contains(destination)).map(|(destination, _)| (destination, None));
                (*prefix, SubnetSpec { routes: dropped.chain(subnet.routes.clone()).collect(), ..subnet.clone() })
            });
            let spec = NetworkSpec { subnets: subnets.collect(), ..place.spec.clone() };
            (name.clone(), NetworkDeclaration { supplier: Arc::clone(&place.supplier), spec, closes: held.spec.ingress.is_some() })
        });
        Self { declarations: declarations.collect(), machines: self.machines.clone() }
    }

    // --- [RESOURCE_PLANS]

    pub(crate) fn plan<'topology>(&'topology self, key: &'topology ResourceKey, observed: &'topology Observed) -> Option<Box<dyn ResourcePlan + 'topology>> {
        let NetworkDeclaration { supplier, spec, .. } = self.declarations.get(&key.network)?;
        let supplier = &**supplier;
        let native = |part: Part| observed.get(&key.beside(part));
        let id = |part: Part| native(part).map(|found| found.identity.id.as_str());
        let derived = |part: &Part| Uuid::new_v5(&spec.owner, part.to_string().as_bytes());
        let (network, owner, source) = (id(Part::Network), derived(&key.part), &Source::Create);
        let after = |parts: Vec<Part>| parts.into_iter().chain([Part::Network]).map(|part| key.beside(part)).collect::<BTreeSet<_>>();
        let firewall = spec.ingress.iter().map(|_| Part::Firewall);
        Some(match &key.part {
            Part::Network =>
                Box::new(PlannedResource::<Network, _> { key, supplier, source: &spec.source, owner: spec.owner, needs: BTreeSet::new(), request: Some(spec), is_whole: true, is_located: false }),
            Part::Subnet(prefix) => {
                let SubnetSpec { source: origin, location, ipv6, .. } = spec.subnets.get(prefix)?;
                let request = network.map(|network| SubnetRequest { network, prefix: *prefix, ipv6: *ipv6, location: location.as_deref() });
                Box::new(PlannedResource::<Subnet, _> { key, supplier, source: origin, owner, needs: after(Vec::new()), request, is_whole: true, is_located: location.is_some() })
            }
            Part::Firewall | Part::Ingress => {
                let closes = key.part == Part::Ingress;
                let needs = after(if closes { vec![Part::Firewall] } else { spec.subnets.keys().copied().map(Part::Subnet).collect() });
                let guarded = spec.subnets.keys().filter(|_| spec.ingress.is_some()).map(|prefix| Some((*prefix, native(Part::Subnet(*prefix))?))).collect_vec();
                let is_whole = guarded.iter().all(Option::is_some);
                let ranges = guarded.into_iter().flatten().flat_map(|(prefix, found)| {
                    let routes = self.routes(&key.network, prefix);
                    let assigned = found.observed.try_as_subnet_ref().into_iter().flat_map(|subnet| &subnet.prefixes).copied().filter(|range| range.addr().is_ipv6());
                    iter::once(prefix).chain(assigned).map(move |range| {
                        let private = routes
                            .iter()
                            .any(|(destination, via)| destination.prefix_len() == 0 && (destination.contains(&range) || destination.contains(&prefix)) && !matches!(via, None | Some(Part::Firewall)));
                        (range, found.identity.id.as_str(), private)
                    })
                });
                let ranges = ranges.collect_vec();
                let subnets = ranges.iter().map(|(range, subnet, _)| (*range, *subnet)).collect();
                let private = ranges.iter().filter(|(.., is_private)| *is_private).map(|(range, ..)| *range).collect();
                let held = native(Part::Firewall).and_then(|found| found.observed.try_as_firewall_ref());
                let ingress = self.ingress(&key.network).unwrap_or_else(|| self.internal_ingress(&key.network).filter(|rule| held.is_some_and(|held| held.ingress.contains(rule))).collect());
                let owner = derived(&Part::Firewall);
                let request = network.map(|network| FirewallRequest { owner, network, subnets, private, ingress, closes });
                Box::new(PlannedResource::<Firewall, _> { key, supplier, source, owner, needs, request, is_whole, is_located: false })
            }
            Part::NatGateway(prefix) => {
                let NatSpec { source: origin, size, addresses, timeouts, .. } = spec.subnets.get(prefix)?.nat.as_ref()?;
                let uplink = spec.uplink(*prefix);
                let is_located = spec.subnets.get(&uplink).is_some_and(|subnet| subnet.location.is_some());
                let place = network.zip(id(Part::Subnet(uplink)));
                let request = place.map(|(inside, subnet)| NatGatewayRequest { network: inside, subnet, size: *size, addresses, timeouts: *timeouts });
                let needs = after(firewall.chain([Part::Subnet(uplink)]).collect());
                Box::new(PlannedResource::<NatGateway, _> { key, supplier, source: origin, owner, needs, request, is_whole: true, is_located })
            }
            Part::Peering(remote) => {
                let far = |part: Part| ResourceKey { part, network: remote.clone() };
                let (other, accepts) = (self.declarations.get(remote)?.spec.owner, key.network < *remote);
                let opened = accepts.then(|| far(Part::Peering(key.network.clone())));
                let needs = iter::once(far(Part::Network)).chain(opened).chain(after(Vec::new())).collect();
                let peer = observed.get(&far(Part::Network)).and_then(|peer| Some((&*peer.identity.id, peer.observed.try_as_network_ref()?)));
                let request = network.zip(peer).map(|(local, (remote_id, peer))| PeeringRequest { network: local, remote: remote_id, peer, accepts });
                let shared = Uuid::new_v5(&spec.owner.min(other), spec.owner.max(other).as_bytes());
                Box::new(PlannedResource::<Peering, _> { key, supplier, source, owner: shared, needs, request, is_whole: true, is_located: false })
            }
            Part::IpForwarding(machine) => {
                let home = spec.subnet_of(machine).map(Part::Subnet);
                let machine = self.machines.get(machine);
                let owner = machine.and_then(|machine| machine.owner).unwrap_or(owner);
                let request = network.zip(home.clone().and_then(id)).zip(machine).map(|((network, subnet), machine)| IpForwardingRequest { network, subnet, machine });
                Box::new(PlannedResource::<IpForwarding, _> { key, supplier, source, owner, needs: after(home.into_iter().collect()), request, is_whole: true, is_located: false })
            }
            Part::RouteTable(prefix) => {
                let (declared_routes, subnet) = (self.routes(&key.network, *prefix), Part::Subnet(*prefix));
                let needs = after(firewall.chain([subnet.clone()]).chain(declared_routes.iter().filter_map(|(_, via)| via.clone())).collect());
                let (deferred, ordered): (Vec<_>, Vec<_>) = declared_routes.into_iter().partition(|(_, via)| matches!(via, Some(Part::IpForwarding(machine)) if !self.machines.contains_key(machine)));
                let deferred = deferred.into_iter().map(|(destination, _)| destination).collect();
                let hops = ordered.into_iter().map(|(destination, via)| (destination, via.map(|via| next_hop(native(via)?, destination)))).collect_vec();
                let is_whole = hops.iter().all(|(_, hop)| *hop != Some(None));
                let members = spec.subnets.get(prefix)?.machines.iter().filter_map(|machine| self.machines.get(machine)).collect();
                let routes = hops.into_iter().map(|(destination, hop)| (destination, hop.flatten())).collect();
                let request = network.zip(id(subnet)).map(|(network, subnet)| RouteTableRequest { network, subnet, routes, deferred, members });
                Box::new(PlannedResource::<RouteTable, _> { key, supplier, source, owner, needs, request, is_whole, is_located: false })
            }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn next_hop(found: &Observation<Resource>, destination: IpNet) -> Option<NextHop> {
    match &found.observed {
        Resource::Firewall(firewall) => firewall.internet_gateway.clone().map(NextHop::InternetGateway),
        Resource::NatGateway(_) => Some(NextHop::NatGateway(found.identity.id.clone())),
        Resource::Peering(_) => Some(NextHop::Peering(found.identity.id.clone())),
        Resource::IpForwarding(forwarding) if forwarding.enabled => {
            let reaches = |hop: &&NextHop| !matches!(hop, NextHop::Address(address) if address.is_ipv4() != destination.addr().is_ipv4());
            forwarding.next_hops.iter().find(reaches).cloned()
        }
        _ => None,
    }
}
