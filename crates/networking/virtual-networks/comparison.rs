use core::{iter, ptr};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Difference, Guarantees, Holder, Lookup, Observation, Owner, Ownership, ProviderError, Records, Refusal, Submission, Supplier, SyncStatus};
use zirbana_provisioning::graph::Action;

use crate::resources::{
    DesiredRoute, Firewall, FirewallRequest, IngressRule, InternetAccess, IpForwarding, IpForwardingRequest, Ipv6Assignment, NatGateway, NatGatewayRequest, Network, Peering, PeeringRequest, Resource,
    RouteTable, RouteTableRequest, Subnet, SubnetRequest,
};
use crate::topology::{Declared, Goal, NatSpec, Observed, Part, ResourceKey, RouteTarget, Source, SubnetSpec, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait ResourcePlan: Send + Sync {
    fn claim(&self) -> (usize, Source, Uuid);

    fn guarantees(&self) -> Guarantees;

    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError>;

    fn compare(&self, goal: Goal, observation: Option<&Observation<Resource>>) -> (Option<Action>, Comparison);

    async fn send(&self, action: Action, observation: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError>;
}

enum Order<Request> {
    Complete(Request),
    Incomplete(Option<Request>),
    Idle(Option<Request>),
}

impl<Request> Order<Request> {
    fn new(request: Option<Request>, is_complete: bool) -> Self {
        match request {
            Some(request) if is_complete => Self::Complete(request),
            request => Self::Incomplete(request),
        }
    }

    const fn known(&self) -> Option<&Request> {
        match self {
            Self::Complete(request) => Some(request),
            Self::Incomplete(request) | Self::Idle(request) => request.as_ref(),
        }
    }

    const fn complete(&self) -> Option<&Request> {
        match self {
            Self::Complete(request) => Some(request),
            Self::Idle(request) => request.as_ref(),
            Self::Incomplete(_) => None,
        }
    }
}

struct PlannedResource<'topology, T, Request> {
    key: &'topology ResourceKey,
    supplier: &'topology dyn Supplier<T>,
    source: &'topology Source,
    owner: Uuid,
    order: Order<Request>,
    is_located: bool,
}

impl<T: zirbana_accounts::Resource + TryFrom<Resource>, Request> PlannedResource<'_, T, Request> {
    fn typed(observation: Option<&Observation<Resource>>) -> Option<Observation<T>> {
        let observation = observation?.clone();
        Some(Observation { observed: T::try_from(observation.observed).ok()?, ..observation })
    }

    fn holder(&self, native: &Observation<T>) -> Holder { self.supplier.holder(native, &Records { requests: [self.owner].into(), ..Records::default() }, None) }

    fn is_marked(&self, native: &Observation<T>) -> bool { self.supplier.guarantees().ownership == Ownership::Writable && self.holder(native) == Holder::Project }

    fn is_removable(&self, native: &Observation<T>) -> bool {
        match self.source {
            Source::Create => self.holder(native) == Holder::Project,
            Source::Adopt { .. } => self.supplier.owns(native, Some(self.owner)),
            Source::Read(_) => false,
        }
    }

    fn permitted(&self, native: &Observation<T>, status: SyncStatus) -> Result<Option<Action>, Refusal> {
        let update = (status != SyncStatus::Synced).then_some(Action::Update);
        let is_separate = matches!(self.key.part, Part::Network | Part::Subnet(_) | Part::NatGateway(_));
        match (self.source, self.holder(native)) {
            (Source::Adopt { mark, .. }, _) => match self.supplier.adoption(native, self.owner, *mark) {
                SyncStatus::OutOfSync => Ok(Some(Action::Adopt)),
                SyncStatus::Refused(reason) => Err(reason),
                SyncStatus::Synced | SyncStatus::Progressing => Ok(update),
            },
            (Source::Read(_), _) if self.is_marked(native) => Ok(Some(Action::Read)),
            (Source::Read(_), _) if status == SyncStatus::OutOfSync && self.order.complete().is_some() => Err(Refusal::Foreign),
            (Source::Read(_), _) | (Source::Create, Holder::Project) => Ok(update),
            (Source::Create, Holder::Unrecorded) if matches!(self.order, Order::Incomplete(_)) => Ok(Some(Action::Create)),
            (Source::Create, Holder::Nobody | Holder::Unrecorded) if matches!(self.key.part, Part::Firewall | Part::IpForwarding(_)) => Ok(update.map(|_| Action::Create)),
            (Source::Create, Holder::Nobody | Holder::Unrecorded) if status == SyncStatus::Synced && (!is_separate || T::removal(native) == SyncStatus::Synced) => Ok(None),
            (Source::Create, Holder::Nobody | Holder::Unrecorded | Holder::Another(_) | Holder::Other(_)) => Err(Refusal::Foreign),
        }
    }
}

#[async_trait]
impl<'topology, T, Request> ResourcePlan for PlannedResource<'topology, T, Request>
where
    T: zirbana_accounts::Resource<Request<'topology> = Request, Change<'topology> = Request> + TryFrom<Resource>,
    Request: Clone + Send + Sync,
    Resource: From<T>,
{
    fn claim(&self) -> (usize, Source, Uuid) { (ptr::from_ref(self.supplier).cast::<()>().addr(), self.source.clone(), self.owner) }

    fn guarantees(&self) -> Guarantees { self.supplier.guarantees() }

    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError> {
        let observation = match (self.source, &self.order) {
            (Source::Read(id) | Source::Adopt { id, .. }, _) => self.supplier.find(Lookup::Id(id)).await?,
            (Source::Create, order) if let Some(request) = order.known() => self.supplier.find_order(request, self.owner).await?,
            (Source::Create, Order::Idle(_)) => None,
            (Source::Create, Order::Complete(_) | Order::Incomplete(_)) => self.supplier.find(Lookup::Owner(self.owner)).await?,
        };
        let is_placed = self.is_located || observation.as_ref().is_none_or(|observation| self.supplier.location().contains(self.supplier.provider(), &observation.location));
        is_placed.ok_or_else(|| self.supplier.provider().refuse(self.key, "it is outside the selected region or zone"))?;
        Ok(observation.map(|native| native.map(Resource::from)))
    }

    fn compare(&self, goal: Goal, observation: Option<&Observation<Resource>>) -> (Option<Action>, Comparison) {
        let existence = |status, exists: bool| Comparison::of(status, Difference::new("resource", !exists, exists));
        let marked = |owner: Option<Uuid>, native: &Observation<T>| Difference::new("owner", owner, &native.owner);
        let native = match (goal, Self::typed(observation), self.source) {
            (Goal::Declared, Some(native), _) => native,
            (Goal::Absent, Some(native), _) => {
                let status = if self.is_removable(&native) { T::removal(&native) } else { SyncStatus::Synced };
                return ((status != SyncStatus::Synced).then_some(Action::Remove), existence(status, true));
            }
            (Goal::Released, Some(native), _) if self.is_marked(&native) => return (Some(Action::Read), Comparison::of(SyncStatus::OutOfSync, marked(None, &native))),
            (Goal::Released, Some(_), _) | (Goal::Absent | Goal::Released, None, _) => return (None, Comparison::default()),
            (Goal::Declared, None, Source::Create) if matches!(self.order, Order::Idle(_)) => return (None, Comparison::default()),
            (Goal::Declared, None, Source::Create) => return (Some(Action::Create), existence(SyncStatus::OutOfSync, false)),
            (Goal::Declared, None, Source::Read(_) | Source::Adopt { .. }) => return (None, existence(SyncStatus::Refused(Refusal::Absent), false)),
        };
        let missing = || Comparison::of(SyncStatus::OutOfSync, Difference::new("dependencies", true, false));
        let compared = self.order.complete().map_or_else(missing, |request| self.supplier.compare(&native, request));
        let comparison = match &native.failure {
            Some(reason) => noted(compared, Some(Refusal::State("the supplier reported a failure")), Difference::new("failure", None::<String>, reason)),
            None if compared.is_changing && compared.differences.is_empty() => noted(compared, None, Difference::new("ready", true, false)),
            None => compared,
        };
        match comparison.status() {
            SyncStatus::Refused(_) => (None, comparison),
            status => match self.permitted(&native, status) {
                Ok(Some(Action::Adopt)) => (Some(Action::Adopt), noted(comparison, None, marked(Some(self.owner), &native))),
                Ok(Some(Action::Read)) => (Some(Action::Read), noted(comparison, None, marked(None, &native))),
                Ok(action) => (action, comparison),
                Err(reason) => (None, noted(comparison, Some(reason), marked(Some(self.owner), &native))),
            },
        }
    }

    async fn send(&self, action: Action, observation: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        let native = Self::typed(observation);
        let operation = match (action, &native, self.order.complete()) {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn noted(comparison: Comparison, refusal: Option<Refusal>, difference: Difference) -> Comparison {
    Comparison { refusal: refusal.or(comparison.refusal), differences: comparison.differences.into_iter().chain([difference]).collect(), ..comparison }
}

impl Topology {
    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> { self.observe_beside(Observed::default(), keys).await }

    pub(crate) async fn observe_beside(&self, mut observed: Observed, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> {
        let (mut waiting, mut remaining) = (BTreeMap::new(), keys.into_iter().collect::<BTreeSet<_>>());
        while let Some(key) = remaining.pop_first() {
            let needs = self.dependencies(&key);
            let is_read = |needed: &&ResourceKey| !waiting.contains_key(*needed) && (key.part == Part::Ingress && needed.part == Part::Firewall || !observed.contains_key(*needed));
            remaining.extend(needs.iter().filter(is_read).cloned());
            waiting.insert(key, needs);
        }
        observed.retain(|key, _| !waiting.contains_key(key));
        while !waiting.is_empty() {
            let rank = waiting.iter().filter(|(_, needs)| !needs.iter().any(|key| waiting.contains_key(key))).map(|(key, _)| key.clone()).collect_vec();
            let known = &observed;
            let reads = stream::iter(rank).map(async move |key| {
                let observation = self.read(&key, known).await?;
                Ok::<_, ProviderError>((key, observation))
            });
            let observations = reads.buffered(self.concurrency()).try_collect::<Vec<_>>().await?;
            observed.extend(observations.into_iter().filter_map(|(key, observation)| {
                waiting.remove(&key);
                Some((key, observation?))
            }));
        }
        Ok(observed)
    }

    fn concurrency(&self) -> usize { self.networks.values().map(|declared| declared.account.limits().concurrency.get()).min().unwrap_or(1) }

    async fn read(&self, key: &ResourceKey, observed: &Observed) -> Result<Option<Observation<Resource>>, ProviderError> {
        let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
        let is_inside = |observation: &Observation<Resource>| observation.observed.try_as_subnet_ref().is_none_or(|subnet| Some(&subnet.network) == network);
        match self.plan(key, observed) {
            _ if key.part == Part::Ingress => Ok(observed.get(&key.beside(Part::Firewall)).cloned()),
            Some(plan) if key.part == Part::Network || network.is_some() => Ok(plan.read().await?.filter(is_inside)),
            _ => Ok(None),
        }
    }

    // --- [CHANGES]

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let keys = self.keys().into_iter().filter(|key| key.network == network);
        Ok(self.actions(Goal::Declared, keys, observed)?.into_iter().map(|(key, action, _)| (key, action)).collect())
    }

    pub async fn check_gateways(&self, network: &str, observed: &Observed) -> Result<(), ProviderError> {
        let Some(Declared { account, spec, .. }) = self.networks.get(network) else { return Ok(()) };
        let ordered =
            self.compare(network, observed).filter(|(_, action, _)| *action == Some(Action::Create)).filter_map(|(key, ..)| if let Part::NatGateway(subnet) = key.part { Some(subnet) } else { None });
        let places = ordered.filter_map(|subnet| Some(spec.subnets.get(&subnet)?.nat.as_ref()?.uplink.unwrap_or(subnet)));
        let zones = places.map(|subnet| {
            let found = observed.get(&ResourceKey { part: Part::Subnet(subnet), network: network.to_owned() }).and_then(|found| found.location.zone.clone());
            found.or_else(|| spec.subnets.get(&subnet)?.location.clone())
        });
        join_all(zones.collect::<BTreeSet<_>>().iter().map(|zone| account.check_gateway_zone(zone.as_deref()))).await.into_iter().collect()
    }

    pub fn compare(&self, network: &str, observed: &Observed) -> impl Iterator<Item = (ResourceKey, Option<Action>, Comparison)> {
        let keys = self.keys().into_iter().filter(move |key| key.network == network);
        self.comparisons(Goal::Declared, keys, observed)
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
        let decided = self.comparisons(goal, keys, observed).filter_map(|(key, action, comparison)| match comparison.refusal {
            None => Some(Ok((key, action?, comparison))),
            Some(refusal) => {
                let provider = self.supplier(&key.network)?.provider();
                Some(Err(match observed.get(&key).and_then(|native| native.failure.as_ref()) {
                    Some(reason) => ProviderError::sdk(provider, "provide a network resource")(format!("{key}: {reason}")),
                    None => provider.refuse(key, refusal),
                }))
            }
        });
        decided.collect()
    }

    // --- [PLANS]

    pub(crate) fn plan<'topology>(&'topology self, key: &'topology ResourceKey, observed: &'topology Observed) -> Option<Box<dyn ResourcePlan + 'topology>> {
        let network = self.networks.get(&key.network)?;
        let Declared { account, spec, .. } = network;
        let supplier = &**account;
        let native = |part: Part| observed.get(&key.beside(part));
        let id = |part: Part| native(part).map(|observation| observation.identity.id.as_str());
        let derived = |part: &Part| Uuid::new_v5(&spec.owner, part.to_string().as_bytes());
        let (inside, owner, source) = (id(Part::Network), derived(&key.part), &Source::Create);
        Some(match &key.part {
            Part::Network => Box::new(PlannedResource::<Network, _> { key, supplier, source: &spec.source, owner: spec.owner, order: Order::Complete(spec), is_located: false }),
            Part::Subnet(prefix) => {
                let SubnetSpec { source: origin, location, ipv6, .. } = spec.subnets.get(prefix)?;
                let ipv6 = if ipv6.is_none() && matches!(origin, Source::Read(_)) { Ipv6Assignment::Unmanaged } else { Ipv6Assignment::from(*ipv6) };
                let request = inside.map(|network| SubnetRequest { network, prefix: *prefix, ipv6, location: location.as_deref() });
                Box::new(PlannedResource::<Subnet, _> { key, supplier, source: origin, owner, order: Order::new(request, true), is_located: location.is_some() })
            }
            Part::Firewall | Part::Ingress => {
                let subnets = spec.subnets.keys().filter(|_| spec.ingress.is_some()).map(|prefix| Some((*prefix, native(Part::Subnet(*prefix))?))).collect_vec();
                let is_whole = subnets.iter().all(Option::is_some);
                let ranges = subnets.into_iter().flatten().flat_map(|(prefix, observation)| {
                    let assigned = observation.observed.try_as_subnet_ref().into_iter().flat_map(|subnet| &subnet.prefixes).copied().filter(|range| range.addr().is_ipv6());
                    iter::once(prefix).chain(assigned).map(move |range| (range, observation.identity.id.as_str(), network.is_translated(prefix, range)))
                });
                let ranges = ranges.collect_vec();
                let firewall = native(Part::Firewall).and_then(|observation| observation.observed.try_as_firewall_ref());
                let ingress =
                    self.ingress(&key.network).unwrap_or_else(|| self.internal_ingress(&key.network).filter(|rule| firewall.is_some_and(|firewall| firewall.ingress.contains(rule))).collect());
                let owner = derived(&Part::Firewall);
                let request = inside.map(|inside| FirewallRequest {
                    owner,
                    network: inside,
                    subnets: ranges.iter().map(|(range, subnet, _)| (*range, *subnet)).collect(),
                    private: ranges.iter().filter(|(.., is_translated)| *is_translated).map(|(range, ..)| *range).collect(),
                    ingress,
                    internet: network.reaches_internet(),
                    closes: key.part == Part::Ingress,
                });
                Box::new(PlannedResource::<Firewall, _> { key, supplier, source, owner, order: Order::new(request, is_whole), is_located: false })
            }
            Part::NatGateway(prefix) => {
                let subnet = spec.subnets.get(prefix)?;
                let NatSpec { source: origin, uplink, size, addresses, timeouts } = subnet.nat.as_ref()?;
                let uplink = match (uplink, origin) {
                    (Some(range), _) => id(Part::Subnet(*range)).map(Some),
                    (None, Source::Create) => Some(None),
                    (None, Source::Read(_) | Source::Adopt { .. }) => Some(observed.get(key).and_then(|observation| observation.observed.try_as_nat_gateway_ref()?.uplink.as_deref())),
                };
                let request = inside.zip(native(Part::Subnet(*prefix))).zip(uplink).map(|((network, observation), uplink)| {
                    let zone = observation.location.zone.as_deref();
                    NatGatewayRequest { network, subnet: &observation.identity.id, zone, uplink, size: *size, addresses, timeouts: *timeouts }
                });
                Box::new(PlannedResource::<NatGateway, _> { key, supplier, source: origin, owner, order: Order::new(request, true), is_located: subnet.location.is_some() })
            }
            Part::Peering(remote) => {
                let far = &self.networks.get(remote)?.spec.owner;
                let peer =
                    observed.get(&ResourceKey { part: Part::Network, network: remote.clone() }).and_then(|observation| Some((&*observation.identity.id, observation.observed.try_as_network_ref()?)));
                let request = inside.zip(peer).map(|(network, (remote_id, peer))| PeeringRequest { network, remote: remote_id, peer, accepts: key.network < *remote });
                let shared = Uuid::new_v5(&spec.owner.min(*far), spec.owner.max(*far).as_bytes());
                Box::new(PlannedResource::<Peering, _> { key, supplier, source, owner: shared, order: Order::new(request, true), is_located: false })
            }
            Part::IpForwarding(name) => {
                let machine = self.machines.get(name);
                let place = inside.zip(spec.subnet_of(name).map(Part::Subnet).and_then(id));
                let request = machine.map(|machine| place.map(|(network, subnet)| IpForwardingRequest { network, subnet, machine }));
                let order = request.map_or(Order::Idle(None), |request| Order::new(request, true));
                let owner = machine.and_then(|machine| machine.owner).unwrap_or(owner);
                Box::new(PlannedResource::<IpForwarding, _> { key, supplier, source, owner, order, is_located: false })
            }
            Part::RouteTable(prefix) => {
                let members = spec.subnets.get(prefix)?.machines.iter().filter_map(|machine| self.machines.get(machine)).collect();
                let routed = network.routes(*prefix).iter().map(|(destination, target)| {
                    let route = match target {
                        None => Some(DesiredRoute::Absent),
                        Some(RouteTarget::Machine(machine)) if !self.machines.contains_key(machine) => Some(DesiredRoute::Deferred),
                        Some(target) => observed.next_hop(&key.network, *prefix, *destination, target).map(DesiredRoute::Through),
                    };
                    (*destination, route)
                });
                let routed = routed.collect_vec();
                let is_whole = routed.iter().all(|(_, route)| route.is_some());
                let is_idle = routed.iter().all(|(_, route)| matches!(route, Some(DesiredRoute::Absent | DesiredRoute::Deferred)));
                let routes = routed.into_iter().map(|(destination, route)| (destination, route.unwrap_or(DesiredRoute::Deferred))).collect();
                let request = inside.zip(id(Part::Subnet(*prefix))).map(|(network, subnet)| RouteTableRequest { network, subnet, routes, members });
                let order = if is_idle { Order::Idle(request) } else { Order::new(request, is_whole) };
                Box::new(PlannedResource::<RouteTable, _> { key, supplier, source, owner, order, is_located: false })
            }
        })
    }
}

impl<Account> Topology<Account> {
    #[must_use]
    pub fn internet_access(&self, network: &str, observed: &Observed, operators: BTreeSet<IngressRule>) -> Option<InternetAccess> {
        let observation = observed.get(&ResourceKey { part: Part::Firewall, network: network.to_owned() })?;
        let firewall = observation.observed.try_as_firewall_ref()?;
        let subnets = self.networks.get(network)?.spec.subnets.keys();
        Some(InternetAccess { operators, desired: self.ingress(network).unwrap_or_default(), ready: observation.ready && firewall.covers(subnets), observed: firewall.clone() })
    }
}
