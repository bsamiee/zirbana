use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use itertools::Itertools;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Difference, Discovery, Guarantees, Identity, Intent, Location, Lookup, ObjectReference, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Refusal, Scope,
    Submission, Supplier, SyncStatus,
};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;

use crate::networks::Networks;
use crate::resources::{
    Firewall, FirewallRequest, IngressRule, IpForwarding, IpForwardingRequest, NatGateway, NatGatewayRequest, Network, Peering, PeeringRequest, Resource, RouteTable, RouteTableRequest, Subnet,
    SubnetRequest,
};
use crate::topology::{Declaration, Declared, Goal, NatSpec, NetworkSpec, Observed, Part, ResourceKey, RouteTarget, Source, SubnetSpec, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Declared,
    Default,
    Recovered,
}

// --- [REQUESTS]

#[derive(Debug, Clone)]
enum Request<'topology> {
    Network(Option<&'topology NetworkSpec>),
    Subnet(Option<SubnetRequest<'topology>>),
    Firewall(Option<FirewallRequest<'topology>>),
    NatGateway(Option<NatGatewayRequest<'topology>>),
    Peering(Option<PeeringRequest<'topology>>),
    IpForwarding(Option<IpForwardingRequest<'topology>>),
    RouteTable(Option<RouteTableRequest<'topology>>),
}

macro_rules! typed {
    ($part:expr, |$supplier:ident, $request:ident| $call:expr) => {
        typed!($part, $supplier, $request, $call; Network, Subnet, Firewall, NatGateway, Peering, IpForwarding, RouteTable)
    };
    ($part:expr, $supplier:ident, $request:ident, $call:expr; $($kind:ident),+) => {
        match &$part.request {
            $(Request::$kind(request) => {
                let ($supplier, $request): (&dyn Supplier<$kind>, _) = ($part.networks, request.as_ref());
                $call
            })+
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Completeness {
    Partial,
    Whole,
    Vacant,
}

// --- [PARTS]

#[derive(Debug, Clone)]
pub struct PlannedPart<'topology> {
    key: &'topology ResourceKey,
    goal: Goal,
    networks: &'topology dyn Networks,
    network: Option<&'topology str>,
    source: &'topology Source,
    owner: Uuid,
    is_located: bool,
    request: Request<'topology>,
    completeness: Completeness,
}

impl Serialize for PlannedPart<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { self.key.serialize(serializer) }
}

impl<'topology> PlannedPart<'topology> {
    // --- [IDENTITY]

    fn reference(&self) -> ObjectReference {
        let identity = Identity { id: self.key.to_string(), immutable: self.owner.to_string() };
        ObjectReference::new::<Observed>(identity, Some(self.owner))
    }

    fn held(&self, object: Option<&ObjectReference>) -> ObjectReference {
        let own = self.reference();
        let Some(recorded) = object.filter(|_| self.origin().is_some()) else { return own };
        ObjectReference { kind: own.kind, owner: recorded.owner.or(own.owner), ..recorded.clone() }
    }

    fn origin(&self) -> Option<Origin<'topology>> {
        match self.source {
            Source::Create => matches!(self.key.part, Part::Network | Part::Subnet(_)).then_some(Origin::Create),
            Source::Read(id) => Some(Origin::Existing(id)),
            Source::Adopt { id, mark } => Some(Origin::Adopt { id, owner: *mark }),
        }
    }

    fn refuse(&self, refusal: Refusal) -> ProviderError { self.networks.provider().refuse(self.key, refusal) }

    // --- [OBSERVATION]

    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError> {
        let outlives_network = match self.key.part {
            Part::Network | Part::NatGateway(_) => true,
            Part::Firewall | Part::Ingress | Part::RouteTable(_) => self.networks.provider() == Provider::Azure,
            Part::Subnet(_) | Part::Peering(_) | Part::IpForwarding(_) => false,
        };
        if self.network.is_none() && !outlives_network {
            return Ok(None);
        }
        let found = typed!(self, |supplier, request| self.find_at(supplier, request).await)?;
        Ok(found.filter(|found| found.observed.try_as_subnet_ref().is_none_or(|subnet| Some(subnet.network.as_str()) == self.network)))
    }

    async fn find_at<T: zirbana_accounts::Resource>(&self, supplier: &dyn Supplier<T>, request: Option<&T::Request<'topology>>) -> Result<Option<Observation<Resource>>, ProviderError>
    where Resource: From<T> {
        let found = match (self.source, request) {
            (Source::Read(id) | Source::Adopt { id, .. }, _) => supplier.find(Lookup::Id(id)).await?,
            (Source::Create, Some(request)) => supplier.find_order(request, self.owner).await?,
            (Source::Create, None) => supplier.find(Lookup::Owner(self.owner)).await?,
        };
        let is_placed = self.is_located || found.as_ref().is_none_or(|found| supplier.location().contains(&found.location));
        is_placed.ok_or_else(|| self.refuse(Refusal::Invalid("it is outside the selected region or zone")))?;
        Ok(found.map(|found| found.map(Resource::from)))
    }

    // --- [COMPARISON]

    fn compare(&self, found: Option<&Observation<Resource>>) -> (Option<Action>, Comparison) {
        match self.key.part {
            Part::Ingress if found.is_none_or(|found| found.owner.is_none()) => (None, Comparison::default()),
            _ => typed!(self, |supplier, request| self.compare_at(supplier, request, found)),
        }
    }

    fn compare_at<T, Asked>(&self, supplier: &dyn Supplier<T>, request: Option<&Asked>, found: Option<&Observation<Resource>>) -> (Option<Action>, Comparison)
    where T: zirbana_accounts::Resource<Request<'topology> = Asked, Change<'topology> = Asked> + TryFrom<Resource> {
        let absent = |status| Comparison::of(status, Difference::new("resource", true, false));
        let native = match (self.goal, decoded::<T>(found), self.source) {
            (_, Some(native), _) => native,
            (Goal::Declared, None, Source::Create) if self.completeness != Completeness::Vacant => return (Some(Action::Create), absent(SyncStatus::OutOfSync)),
            (Goal::Declared, None, Source::Read(_) | Source::Adopt { .. }) => return (None, absent(SyncStatus::Refused(Refusal::Absent))),
            (Goal::Declared | Goal::Released | Goal::Absent, None, _) => return (None, Comparison::default()),
        };
        let is_ours = native.is_owned_by(self.owner);
        let is_marked = is_ours && supplier.guarantees().ownership == Ownership::Writable;
        let marked = |owner: Option<Uuid>| Difference::new("owner", owner, &native.owner);
        match (self.goal, self.source) {
            (Goal::Declared, _) => (),
            (Goal::Released, _) if is_marked => return (Some(Action::Read), Comparison::of(SyncStatus::OutOfSync, marked(None))),
            (Goal::Absent, Source::Create) if is_ours => return removal(&native),
            (Goal::Absent, Source::Adopt { .. }) if supplier.owns(&native, Some(self.owner)) => return removal(&native),
            (Goal::Released | Goal::Absent, _) => return (None, Comparison::default()),
        }

        // --- [DECLARATION]

        let request = self.order(request);
        let compared = request.map_or_else(|| Comparison::of(SyncStatus::OutOfSync, Difference::new("dependencies", true, false)), |request| supplier.compare(&native, request));
        let compared = match native.failure() {
            Some(reason) => noted(compared, Some(Refusal::State("the supplier reported a failure")), Difference::new("failure", None::<&str>, reason)),
            None if compared.is_changing && compared.differences.is_empty() => noted(compared, None, Difference::new("ready", true, false)),
            None => compared,
        };
        let status = compared.status();
        let update = (status != SyncStatus::Synced).then_some(Action::Update);
        let is_setting = matches!(self.key.part, Part::Firewall | Part::Ingress | Part::IpForwarding(_));
        let is_shared = || status == SyncStatus::Synced && (matches!(self.key.part, Part::Peering(_) | Part::RouteTable(_)) || T::removal(&native) == SyncStatus::Synced);
        let decided = match self.source {
            _ if compared.refusal.is_some() => Ok(None),
            Source::Adopt { mark, .. } => match supplier.adoption(&native, self.owner, *mark) {
                SyncStatus::OutOfSync => Ok(Some(Action::Adopt)),
                SyncStatus::Refused(reason) => Err(reason),
                SyncStatus::Synced | SyncStatus::Progressing => Ok(update),
            },
            Source::Read(_) if is_marked => Ok(Some(Action::Read)),
            Source::Read(_) if status == SyncStatus::OutOfSync && request.is_some() => Err(Refusal::Foreign),
            Source::Create if is_ours => Ok(update),
            Source::Create if native.owner.is_none() && (is_setting || request.is_none()) => Ok(update.map(|_| Action::Create)),
            Source::Create if native.owner.is_none() && is_shared() => Ok(None),
            Source::Create => Err(Refusal::Foreign),
            Source::Read(_) => Ok(update),
        };
        match decided {
            Ok(Some(Action::Adopt)) => (Some(Action::Adopt), noted(compared, None, marked(Some(self.owner)))),
            Ok(Some(Action::Read)) => (Some(Action::Read), noted(compared, None, marked(None))),
            Ok(action) => (action, compared),
            Err(reason) => (None, noted(compared, Some(reason), marked(Some(self.owner)))),
        }
    }

    fn order<'asked, Asked>(&self, request: Option<&'asked Asked>) -> Option<&'asked Asked> { request.filter(|_| self.completeness != Completeness::Partial) }

    fn due(&self, found: Option<&Observation<Resource>>) -> Result<Option<Action>, ProviderError> {
        let (action, comparison) = self.compare(found);
        let Some(refusal) = comparison.refusal else { return Ok(action) };
        let told = comparison.differences.iter().format_with(", ", |difference, out| out(&format_args!("{}: {}", difference.field, difference.observed)));
        Err(self.networks.provider().refuse(format_args!("{} ({told})", self.key), refusal))
    }

    // --- [CHANGES]

    async fn advance(&self, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError> {
        match self.compare(found).0 {
            Some(action) => typed!(self, |supplier, asked| self.submit_at(supplier, asked, action, found, request).await),
            None => Ok(Submission { id: None, operation: Operation::default() }),
        }
    }

    async fn submit_at<T, Asked>(&self, supplier: &dyn Supplier<T>, asked: Option<&Asked>, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError>
    where
        T: zirbana_accounts::Resource<Request<'topology> = Asked, Change<'topology> = Asked> + TryFrom<Resource>,
        Asked: Sync,
    {
        let native = decoded::<T>(found);
        let object = native.as_ref().map(|native| ObjectReference::new::<T>(native.identity.clone(), Some(self.owner)));
        let order = || self.order(asked).ok_or_else(|| self.refuse(Refusal::State("a resource it refers to does not exist yet")));
        let (intent, request) = match (action, &object, self.source) {
            (Action::Adopt, Some(object), Source::Adopt { mark, .. }) => (Intent::Adopt { id: &object.identity.id, lost: *mark }, self.owner),
            (Action::Read, Some(object), _) => (Intent::Release(object), request),
            (Action::Remove, Some(object), _) => (Intent::Remove(object), request),
            (_, Some(object), _) => (Intent::Change { object, change: order()?, forced: None }, request),
            (_, None, _) => (Intent::Create(order()?), self.owner),
        };
        supplier.submit(&intent, native.as_ref(), request).await
    }

    // --- [RECORDS]

    pub async fn settle(&self, within: Duration) -> Result<Observed, ProviderError> { Ok((self as &dyn Supplier<Observed>).settle(&self.reference(), &self, Uuid::new_v4(), within).await?.observed) }

    async fn settle_in<R, E>(&self, step: &mut Step<'_, R, E>, current: Option<&ObjectReference>) -> Result<Option<(ObjectReference, Provenance)>, E>
    where
        R: Resources,
        E: From<Failure<R::Address, ProviderError>>,
    {
        let (supplier, mut is_recovered): (&dyn Supplier<Observed>, _) = (self, false);
        if let Some(origin) = self.origin() {
            let obtained = step.obtain(supplier, origin, current.map(|current| self.held(Some(current))), async |step| {
                let created = step.create(supplier, ()).await?;
                is_recovered = !step.has_created::<Observed>();
                Ok(created)
            });
            obtained.await?;
        }
        let settled = self.converge(step).await?;
        let Some(found) = settled.get(self.key) else { return Ok(None) };
        let object = self.record(step, found).await?;
        let provenance = match self.source {
            Source::Create if found.observed.is_default() => Provenance::Default,
            Source::Create if is_recovered => Provenance::Recovered,
            Source::Create | Source::Read(_) | Source::Adopt { .. } => Provenance::Declared,
        };
        Ok(Some((object, provenance)))
    }

    async fn converge<R: Resources, E>(&self, step: &mut Step<'_, R, E>) -> Result<Observed, Failure<R::Address, ProviderError>> {
        Ok(step.change(self as &dyn Supplier<Observed>, &self.reference(), self, None).await?.observed)
    }

    async fn record<R: Resources, E>(&self, step: &Step<'_, R, E>, found: &Observation<Resource>) -> Result<ObjectReference, Failure<R::Address, ProviderError>> {
        let owner = (!matches!(self.source, Source::Read(_))).then_some(self.owner);
        let recording = async { typed!(self, |supplier, _asked| supplier.record(&decoded(Some(found)).ok_or_else(|| self.refuse(Refusal::Replaced))?, owner).await) };
        Ok(step.bounded(recording).await??)
    }
}

#[async_trait]
impl Scope for PlannedPart<'_> {
    fn provider(&self) -> Provider { self.networks.provider() }

    fn location(&self) -> &Location { if self.key.part == Part::Network { self.networks.location() } else { const { &Location { region: None, zone: None } } } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.networks.account().await }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> { self.networks.progress(receipt).await }
}

#[async_trait]
impl Supplier<Observed> for PlannedPart<'_> {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: typed!(self, |supplier, _asked| supplier.guarantees().idempotency) } }

    fn list(&self) -> Discovery<'_, Observed> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Observed>>, ProviderError> {
        let found = self.read().await?;
        let due = self.due(found.as_ref())?;
        let found = found.filter(|_| self.goal == Goal::Declared || due.is_some());
        let own = self.reference().identity;
        let identity = match (lookup, &found) {
            (Lookup::Id(id), _) if id == own.id => own,
            (Lookup::Id(_) | Lookup::Owner(_), Some(found)) => found.identity.clone(),
            (Lookup::Id(_) | Lookup::Owner(_), None) => return Ok(None),
        };
        let owner = if let Lookup::Owner(owner) = lookup { Some(Owner::Request(owner)) } else { None };
        let location = found.as_ref().map_or_default(|found| found.location.clone());
        let (condition, parts) = (found.is_some().into(), found.into_iter().map(|found| (self.key.clone(), found)).collect());
        Ok(Some(Observation { location, ..Observation::new(identity.id, identity.immutable, owner, condition, Observed(parts)) }))
    }

    async fn create(&self, (): <Observed as zirbana_accounts::Resource>::Request<'_>, request: Uuid) -> Result<Submission, ProviderError> { self.advance(None, request).await }

    async fn apply(&self, found: &Observation<Observed>, _: &<Observed as zirbana_accounts::Resource>::Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        self.advance(found.observed.get(self.key), request).await.map(Operation::from)
    }

    async fn delete(&self, found: &Observation<Observed>, request: Uuid) -> Result<Operation, ProviderError> { self.advance(found.observed.get(self.key), request).await.map(Operation::from) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl zirbana_accounts::Resource for Observed {
    type Request<'input> = ();
    type Change<'input> = &'input PlannedPart<'input>;

    const KIND: &'static str = "part of a network";

    fn compare(found: &Observation<Self>, part: &&PlannedPart<'_>, (): ()) -> Comparison {
        let (action, comparison) = part.compare(found.observed.get(part.key));
        action.map_or_default(|_| comparison)
    }

    fn remainder(found: &Observation<Self>) -> Value { json!(found.observed) }
}

fn decoded<T: TryFrom<Resource>>(found: Option<&Observation<Resource>>) -> Option<Observation<T>> {
    let found = found?.clone();
    Some(Observation { observed: T::try_from(found.observed).ok()?, ..found })
}

fn noted(comparison: Comparison, refusal: Option<Refusal>, difference: Difference) -> Comparison {
    Comparison { refusal: refusal.or(comparison.refusal), differences: comparison.differences.into_iter().chain([difference]).collect(), ..comparison }
}

fn removal<T: zirbana_accounts::Resource>(native: &Observation<T>) -> (Option<Action>, Comparison) {
    let status = T::removal(native);
    ((status != SyncStatus::Synced).then_some(Action::Remove), Comparison::of(status, Difference::new("resource", Value::Null, native)))
}

impl Topology {
    pub fn planned<'topology>(&'topology self, key: &'topology ResourceKey, goal: Goal, observed: &'topology Observed) -> Option<PlannedPart<'topology>> {
        let network = self.networks.get(&key.network)?;
        let (Declared { account, spec, .. }, Declaration { source, owner, .. }) = (network, self.declaration(key)?);
        let native = |part: Part| observed.get(&key.beside(part));
        let id = |part: Part| native(part).map(|found| found.identity.id.as_str());
        let inside = id(Part::Network);
        let (request, completeness) = match &key.part {
            Part::Network => (Request::Network(Some(spec)), Completeness::Whole),
            Part::Subnet(prefix) => {
                let SubnetSpec { location, ipv6, .. } = spec.subnets.get(prefix)?;
                let request = inside.map(|network| SubnetRequest { network, prefix: *prefix, ipv6: *ipv6, keeps_ipv6: matches!(source, Source::Read(_)), location: location.as_deref() });
                (Request::Subnet(request), Completeness::Whole)
            }
            Part::Firewall | Part::Ingress => {
                let subnets = spec.subnets.keys().filter(|_| spec.ingress.is_some()).map(|prefix| Some((*prefix, native(Part::Subnet(*prefix))?))).collect_vec();
                let completeness = if subnets.iter().all(Option::is_some) { Completeness::Whole } else { Completeness::Partial };
                let ranges = subnets.into_iter().flatten().flat_map(|(prefix, found)| {
                    let assigned = found.observed.try_as_subnet_ref().into_iter().flat_map(|subnet| &subnet.prefixes).copied().filter(|range| range.addr().is_ipv6());
                    iter::once(prefix).chain(assigned).map(move |range| (range, found.identity.id.as_str(), network.is_translated(prefix, range)))
                });
                let ranges = ranges.collect_vec();
                let firewall = native(Part::Firewall).and_then(|found| found.observed.try_as_firewall_ref());
                let is_open = |rule: &IngressRule| firewall.is_some_and(|firewall| firewall.ingress.contains(rule));
                let request = inside.map(|inside| FirewallRequest {
                    owner,
                    network: inside,
                    subnets: ranges.iter().map(|(range, subnet, _)| (*range, *subnet)).collect(),
                    private: ranges.iter().filter(|(.., is_translated)| *is_translated).map(|(range, ..)| *range).collect(),
                    ingress: self.ingress(&key.network).unwrap_or_else(|| self.internal_ingress(&key.network).filter(is_open).collect()),
                    internet: network.reaches_internet(),
                    closes: key.part == Part::Ingress,
                });
                (Request::Firewall(request), completeness)
            }
            Part::NatGateway(prefix) => {
                let NatSpec { uplink, size, addresses, timeouts, .. } = spec.subnets.get(prefix)?.nat.as_ref()?;
                let uplink = match (uplink, source) {
                    (Some(range), _) => id(Part::Subnet(*range)).map(Some),
                    (None, Source::Create) => Some(None),
                    (None, Source::Read(_) | Source::Adopt { .. }) => Some(observed.get(key).and_then(|found| found.observed.try_as_nat_gateway_ref()?.uplink.as_deref())),
                };
                let request = inside.zip(native(Part::Subnet(*prefix))).zip(uplink).map(|((network, subnet), uplink)| {
                    let zone = subnet.location.zone.as_deref();
                    NatGatewayRequest { network, subnet: &subnet.identity.id, zone, uplink, size: *size, addresses, timeouts: *timeouts }
                });
                (Request::NatGateway(request), Completeness::Whole)
            }
            Part::Peering(remote) => {
                let far = observed.get(&ResourceKey { part: Part::Network, network: remote.clone() });
                let request = inside.zip(far).and_then(|(network, far)| {
                    let peer = far.observed.try_as_network_ref()?;
                    Some(PeeringRequest { network, remote: &far.identity.id, peer, accepts: key.network < *remote })
                });
                (Request::Peering(request), Completeness::Whole)
            }
            Part::IpForwarding(name) => {
                let machine = self.machines.get(name)?;
                let request = inside.zip(spec.subnet_of(name).map(Part::Subnet).and_then(id)).map(|(network, subnet)| IpForwardingRequest { network, subnet, machine });
                (Request::IpForwarding(request), Completeness::Whole)
            }
            Part::RouteTable(prefix) => {
                let members = spec.subnets.get(prefix)?.machines.iter().filter_map(|machine| self.machines.get(machine)).collect();
                let stated = network.routes(*prefix);
                let led = stated.iter().filter_map(|(destination, target)| match target {
                    None => Some((*destination, None)),
                    Some(target) => Some((*destination, Some(observed.next_hop(&key.network, *prefix, *destination, target)?))),
                });
                let routes = led.collect::<BTreeMap<_, _>>();
                let is_deferred = |target: &Option<RouteTarget>| matches!(target, Some(RouteTarget::Machine(machine)) if !self.machines.contains_key(machine));
                let left = || stated.iter().filter(|(destination, _)| !routes.contains_key(destination));
                let completeness = if left().any(|(_, target)| !is_deferred(target)) {
                    Completeness::Partial
                } else if routes.values().any(Option::is_some) {
                    Completeness::Whole
                } else {
                    Completeness::Vacant
                };
                let unresolved = left().map(|(destination, _)| *destination).collect();
                let request = inside.zip(id(Part::Subnet(*prefix))).map(|(network, subnet)| RouteTableRequest { network, subnet, routes, unresolved, members });
                (Request::RouteTable(request), completeness)
            }
        };
        let is_located = matches!(&key.part, Part::Subnet(prefix) | Part::NatGateway(prefix) if spec.subnets.get(prefix).is_some_and(|subnet| subnet.location.is_some()));
        Some(PlannedPart { key, goal, networks: &**account, network: inside, source, owner, is_located, request, completeness })
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> {
        let (mut unread, mut remaining) = (BTreeSet::new(), keys.into_iter().collect::<BTreeSet<_>>());
        while let Some(key) = remaining.pop_first() {
            remaining.extend(self.dependencies(&key).into_iter().filter(|needed| !unread.contains(needed)));
            unread.insert(key);
        }
        let mut ranks = BTreeMap::<_, Vec<_>>::new();
        unread.into_iter().for_each(|key| ranks.entry(self.rank(&key)).or_default().push(key));
        let concurrency = self.networks.values().map(|declared| declared.account.limits().concurrency.get()).min().unwrap_or(1);
        let mut observed = Observed::default();
        for rank in ranks.into_values() {
            let known = &observed;
            let reads = stream::iter(rank).map(async move |key| {
                let found = match self.planned(&key, Goal::Declared, known) {
                    _ if key.part == Part::Ingress => known.get(&key.beside(Part::Firewall)).cloned(),
                    Some(part) => part.read().await?,
                    None => None,
                };
                Ok::<_, ProviderError>(found.map(|found| (key, found)))
            });
            let found = reads.buffered(concurrency).try_collect::<Vec<_>>().await?;
            observed.extend(found.into_iter().flatten());
        }
        Ok(observed)
    }

    fn rank(&self, key: &ResourceKey) -> usize { self.dependencies(key).iter().map(|needed| self.rank(needed) + 1).max().unwrap_or_default() }

    pub async fn recorded(&self, key: &ResourceKey, object: Option<&ObjectReference>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let observed = self.observe([key.clone()]).await?;
        let Some(part) = self.planned(key, Goal::Absent, &observed) else { return Ok(None) };
        let found = (&part as &dyn Supplier<Observed>).recorded(&part.held(object)).await?;
        Ok(found.and_then(|mut found| found.observed.remove(key)))
    }

    // --- [COMPARISON]

    pub fn compare(&self, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> impl Iterator<Item = (ResourceKey, Option<Action>, Comparison)> {
        keys.into_iter().filter_map(move |key| {
            let (action, comparison) = self.planned(&key, Goal::Declared, observed)?.compare(observed.get(&key));
            Some((key, action, comparison))
        })
    }

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> { self.due(Goal::Declared, self.keys_of(network), observed) }

    pub(crate) fn due(&self, goal: Goal, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let decided = keys.into_iter().filter_map(|key| {
            let due = self.planned(&key, goal, observed)?.due(observed.get(&key)).transpose()?;
            Some(due.map(|action| (key, action)))
        });
        decided.collect()
    }

    pub async fn check_gateways(&self, network: &str, observed: &Observed) -> Result<(), ProviderError> {
        let Some(Declared { account, spec, .. }) = self.networks.get(network) else { return Ok(()) };
        let zones = self.compare(self.keys_of(network), observed).filter(|(_, action, _)| *action == Some(Action::Create)).filter_map(|(key, ..)| {
            let Part::NatGateway(prefix) = key.part else { return None };
            let place = spec.subnets.get(&prefix)?.nat.as_ref()?.uplink.unwrap_or(prefix);
            let found = observed.get(&key.beside(Part::Subnet(place))).and_then(|found| found.location.zone.clone());
            Some(found.or_else(|| spec.subnets.get(&place)?.location.clone()))
        });
        join_all(zones.collect::<BTreeSet<_>>().iter().map(|zone| account.check_gateway_zone(zone.as_deref()))).await.into_iter().collect()
    }

    // --- [CHANGES]

    pub async fn settle<R, E>(&self, step: &mut Step<'_, R, E>, keys: &[ResourceKey], current: Option<&ObjectReference>) -> Result<Option<(ObjectReference, Provenance)>, E>
    where
        R: Resources,
        E: From<Failure<R::Address, ProviderError>>,
    {
        let mut settled = None;
        for key in keys {
            let observed = self.observe_in(step, key).await?;
            if let Some(part) = self.planned(key, Goal::Declared, &observed) {
                settled = part.settle_in(step, current).await?;
            }
        }
        Ok(settled)
    }

    pub async fn release<R: Resources, E>(&self, step: &mut Step<'_, R, E>, keys: &[ResourceKey], object: &ObjectReference) -> Result<(), Failure<R::Address, ProviderError>> {
        self.withdraw(step, Goal::Released, keys.iter().cloned(), Some(object)).await
    }

    pub async fn remove<R: Resources, E>(&self, step: &mut Step<'_, R, E>, keys: &[ResourceKey], object: Option<&ObjectReference>) -> Result<(), Failure<R::Address, ProviderError>> {
        self.withdraw(step, Goal::Absent, keys.iter().flat_map(ResourceKey::removal_keys), object).await
    }

    async fn withdraw<R: Resources, E>(
        &self,
        step: &mut Step<'_, R, E>,
        goal: Goal,
        keys: impl Iterator<Item = ResourceKey>,
        object: Option<&ObjectReference>,
    ) -> Result<(), Failure<R::Address, ProviderError>> {
        for key in keys {
            let observed = self.observe_in(step, &key).await?;
            let Some(part) = self.planned(&key, goal, &observed) else { continue };
            let recorded = object.filter(|_| part.origin().is_some());
            if goal == Goal::Released || recorded.is_none() {
                part.converge(step).await?;
            }
            if recorded.is_some() {
                step.remove(&part as &dyn Supplier<Observed>, &part.held(recorded)).await?;
            }
        }
        Ok(())
    }

    async fn observe_in<R: Resources, E>(&self, step: &Step<'_, R, E>, key: &ResourceKey) -> Result<Observed, Failure<R::Address, ProviderError>> {
        Ok(step.bounded(self.observe([key.clone()])).await??)
    }
}
