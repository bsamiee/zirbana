use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, future::join_all, stream, stream::FuturesUnordered};
use itertools::{Either, Itertools};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Difference, Discovery, Guarantees, Identity, Limits, Location, Lookup, ObjectReference, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Refusal, Scope,
    Submission, Supplier, SyncStatus, gone,
};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;

use crate::networks::Networks;
use crate::resources::{
    Firewall, FirewallRequest, IngressRule, IpForwarding, IpForwardingRequest, NatGateway, NatGatewayRequest, Network, Peering, PeeringRequest, Resource, RouteTable, RouteTableRequest, Subnet,
    SubnetRequest,
};
use crate::topology::{Declared, Goal, NatSpec, NetworkSpec, Observed, Part, PartSpec, ResourceKey, RouteTarget, SubnetSpec, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Declared,
    Default,
    Recovered,
}

#[derive(Debug)]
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
        match &$part.declaration.request {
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

#[derive(Debug)]
pub(crate) struct Declaration<'topology> {
    pub origin: &'topology Origin = const { &Origin::Create },
    pub owner: Uuid,
    network: Option<&'topology str> = None,
    needed: BTreeSet<ResourceKey> = BTreeSet::new(),
    spec: Option<PartSpec> = None,
    request: Request<'topology>,
    completeness: Completeness = Completeness::Whole,
    is_located: bool = false,
}

#[derive(Debug, Serialize)]
struct Decision {
    found: Option<Observation<Resource>>,
    #[serde(skip)]
    change: Option<(Action, Comparison)>,
}

impl zirbana_accounts::Resource for Decision {
    type Request<'input> = ();
    type Change<'input> = &'input ResourceKey;

    const KIND: &'static str = "part of a network";

    fn compare(part: &Observation<Self>, _: &&ResourceKey, (): ()) -> Comparison { part.observed.change.as_ref().map_or_default(|(_, comparison)| comparison.clone()) }
    fn remainder(part: &Observation<Self>) -> Value { json!(part.observed) }
}

#[derive(Debug)]
struct PlannedPart<'topology> {
    key: &'topology ResourceKey,
    goal: Goal,
    networks: &'topology dyn Networks,
    declaration: Declaration<'topology>,
}

impl<'topology> PlannedPart<'topology> {
    fn reference(&self) -> ObjectReference {
        let owner = self.declaration.owner;
        ObjectReference::new::<Decision>(Identity { id: self.key.to_string(), immutable: owner.to_string() }, Some(owner))
    }

    fn held(&self, object: Option<&ObjectReference>) -> Option<ObjectReference> {
        let (own, object) = (self.reference(), object.filter(|_| self.origin().is_some())?);
        Some(ObjectReference { kind: own.kind, owner: object.owner.or(own.owner), ..object.clone() })
    }

    fn origin(&self) -> Option<&'topology Origin> {
        let is_obtained = *self.declaration.origin != Origin::Create || matches!(self.key.part, Part::Network | Part::Subnet(_));
        is_obtained.then_some(self.declaration.origin)
    }

    fn refuse(&self, refusal: Refusal) -> ProviderError { self.networks.provider().refuse(self.key, refusal) }

    // --- [OBSERVATION]

    async fn read(&self) -> Result<Option<Observation<Resource>>, ProviderError> {
        let Declaration { network, completeness, .. } = self.declaration;
        let may_stand = match self.key.part {
            Part::Network | Part::NatGateway(_) => true,
            Part::Firewall | Part::Ingress | Part::RouteTable(_) => network.is_some() || Supplier::<Network>::capabilities(self.networks).separates_parts,
            Part::Subnet(_) | Part::Peering(_) => network.is_some(),
            Part::IpForwarding(_) => network.is_some() && completeness != Completeness::Vacant,
        };
        if !may_stand {
            return Ok(None);
        }
        let found = typed!(self, |supplier, request| self.find_at(supplier, request).await)?;
        Ok(found.filter(|found| found.observed.try_as_subnet_ref().is_none_or(|subnet| Some(subnet.network.as_str()) == network)))
    }

    async fn find_at<T: zirbana_accounts::Resource>(&self, supplier: &dyn Supplier<T>, request: Option<&T::Request<'topology>>) -> Result<Option<Observation<Resource>>, ProviderError>
    where Resource: From<T> {
        let Declaration { origin, owner, is_located, .. } = self.declaration;
        let found = match (origin, request) {
            (Origin::Existing(id) | Origin::Adopt { id, .. }, _) => supplier.find(Lookup::Id(id)).await?,
            (Origin::Create, Some(request)) => supplier.find_order(request, owner).await?,
            (Origin::Create, None) => supplier.find(Lookup::Owner(owner)).await?,
        };
        let is_placed = is_located || found.as_ref().is_none_or(|found| supplier.location().contains(&found.location));
        is_placed.ok_or_else(|| self.refuse(Refusal::Invalid("it is outside the selected region or zone")))?;
        Ok(found.map(|found| found.map(Resource::from)))
    }

    // --- [COMPARISON]

    fn compare(&self, found: Option<&Observation<Resource>>) -> (Option<Action>, Comparison) {
        let exceeds = |firewall: &Firewall| matches!(&self.declaration.request, Request::Firewall(Some(request)) if !firewall.ingress.is_subset(&firewall.managed(request)));
        let is_open = |found: &Observation<Resource>| found.owner.is_some() && (!found.is_ready() || found.observed.try_as_firewall_ref().is_some_and(exceeds));
        if self.key.part == Part::Ingress && !found.is_some_and(is_open) {
            return (None, Comparison::default());
        }
        typed!(self, |supplier, request| self.compare_at(supplier, request, found))
    }

    fn compare_at<T, Asked>(&self, supplier: &dyn Supplier<T>, request: Option<&Asked>, found: Option<&Observation<Resource>>) -> (Option<Action>, Comparison)
    where T: zirbana_accounts::Resource<Request<'topology> = Asked, Change<'topology> = Asked> + TryFrom<Resource> {
        let Declaration { origin, owner, completeness, .. } = self.declaration;
        let absent = |status| Comparison::of(status, Difference::new("resource", true, false));
        let Some(native) = decoded::<T>(found) else {
            return match (self.goal, origin) {
                (Goal::Declared, Origin::Create) if completeness != Completeness::Vacant => (Some(Action::Create), absent(SyncStatus::OutOfSync)),
                (Goal::Declared, Origin::Existing(_) | Origin::Adopt { .. }) => (None, absent(SyncStatus::Refused(Refusal::Absent))),
                (Goal::Declared | Goal::Released | Goal::Absent, _) => (None, Comparison::default()),
            };
        };
        let is_ours = native.is_owned_by(owner);
        let is_marked = is_ours && supplier.guarantees().ownership == Ownership::Writable;
        let marked = |owner: Option<Uuid>| Difference::new("owner", owner, &native.owner);
        match (self.goal, origin) {
            (Goal::Declared, _) => (),
            (Goal::Released, _) if is_marked => return (Some(Action::Read), Comparison::of(SyncStatus::OutOfSync, marked(None))),
            (Goal::Absent, Origin::Create) if is_ours => return removal(&native),
            (Goal::Absent, Origin::Adopt { .. }) if supplier.adoption(&native, owner, None) == SyncStatus::Synced => return removal(&native),
            (Goal::Released | Goal::Absent, _) => return (None, Comparison::default()),
        }

        let compared = request.map(|request| supplier.compare(&native, request));
        let request = self.order(request);
        let compared = match compared {
            Some(compared) if request.is_some() || compared.refusal.is_some() => compared,
            Some(_) | None => Comparison::of(SyncStatus::OutOfSync, Difference::new("dependencies", true, false)),
        };
        let compared = match native.failure() {
            Some(reason) => noted(compared, Some(Refusal::State("the supplier reported a failure")), Some(Difference::new("failure", None::<&str>, reason))),
            None if compared.is_changing && compared.differences.is_empty() => noted(compared, None, Some(Difference::new("ready", true, false))),
            None => compared,
        };
        let status = compared.status();
        let update = (status != SyncStatus::Synced).then_some(Action::Update);
        let is_setting = matches!(self.key.part, Part::Firewall | Part::Ingress | Part::IpForwarding(_) | Part::RouteTable(_));
        let is_shared = || status == SyncStatus::Synced && (matches!(self.key.part, Part::Peering(_)) || T::removal(&native) == SyncStatus::Synced);
        let decided = match origin {
            _ if compared.refusal.is_some() => Ok(None),
            Origin::Adopt { mark, .. } => match supplier.adoption(&native, owner, *mark) {
                SyncStatus::OutOfSync => Ok(Some(Action::Adopt)),
                SyncStatus::Refused(reason) => Err(reason),
                SyncStatus::Synced | SyncStatus::Progressing => Ok(update),
            },
            Origin::Existing(_) if is_marked => Ok(Some(Action::Read)),
            Origin::Existing(_) if status == SyncStatus::OutOfSync && request.is_some() => Err(Refusal::Foreign),
            Origin::Create if is_ours => Ok(update),
            Origin::Create if native.owner.is_none() && (is_setting || request.is_none()) => Ok(update.map(|_| Action::Create)),
            Origin::Create if native.owner.is_none() && is_shared() => Ok(None),
            Origin::Create => Err(Refusal::Foreign),
            Origin::Existing(_) => Ok(update),
        };
        let mark = match decided {
            Ok(Some(Action::Adopt)) | Err(_) => Some(marked(Some(owner))),
            Ok(Some(Action::Read)) => Some(marked(None)),
            Ok(_) => None,
        };
        (decided.unwrap_or_default(), noted(compared, decided.err(), mark))
    }

    fn order<'asked, Asked>(&self, request: Option<&'asked Asked>) -> Option<&'asked Asked> { request.filter(|_| self.declaration.completeness != Completeness::Partial) }

    fn decide(&self, found: Option<Observation<Resource>>) -> Result<Decision, ProviderError> {
        let (action, comparison) = self.compare(found.as_ref());
        if let Some(refusal) = comparison.refusal {
            let told = comparison.differences.iter().format_with(", ", |difference, out| out(&format_args!("{}: {}", difference.field, difference.observed)));
            return Err(self.networks.provider().refuse(format_args!("{} ({told})", self.key), refusal));
        }
        Ok(Decision { found: found.filter(|_| self.goal == Goal::Declared || action.is_some()), change: action.map(|action| (action, comparison)) })
    }

    // --- [CHANGES]

    async fn submit(&self, Decision { found, change }: &Decision, request: Uuid) -> Result<Submission, ProviderError> {
        match change {
            Some((action, comparison)) if comparison.status() == SyncStatus::OutOfSync => typed!(self, |supplier, asked| self.submit_at(supplier, asked, *action, found.as_ref(), request).await),
            Some(_) | None => Ok(Submission { id: None, operation: Operation::default() }),
        }
    }

    async fn submit_at<T, Asked>(&self, supplier: &dyn Supplier<T>, asked: Option<&Asked>, action: Action, found: Option<&Observation<Resource>>, request: Uuid) -> Result<Submission, ProviderError>
    where
        T: zirbana_accounts::Resource<Request<'topology> = Asked, Change<'topology> = Asked> + TryFrom<Resource>,
        Asked: Clone + Sync,
    {
        let owner = self.declaration.owner;
        let order = || self.order(asked).ok_or_else(|| self.refuse(Refusal::State("a resource it refers to does not exist yet")));
        let Some(native) = decoded::<T>(found) else {
            let order = order()?;
            supplier.review(order)?;
            return supplier.create(order.clone(), owner).await;
        };
        let operation = match action {
            Action::Adopt => supplier.mark(&native, owner).await,
            Action::Read => supplier.mark(&native, Owner::NOBODY).await,
            Action::Remove => gone(supplier.delete(&native, request).await),
            Action::Keep | Action::Check | Action::Create | Action::Update | Action::Replace | Action::Run => supplier.apply(&native, order()?, request).await,
        };
        operation.map(|operation| Submission { id: None, operation })
    }

    async fn settle<R: Resources>(&self, step: &mut Step<'_, R>, object: Option<&ObjectReference>) -> Result<Option<(ObjectReference, Provenance)>, R::Error>
    where R::Error: From<ProviderError> {
        let (supplier, held, mut is_recovered): (&dyn Supplier<Decision>, _, _) = (self, self.held(object), false);
        if let Some(origin) = self.origin().filter(|_| self.goal == Goal::Declared)
            && step.obtain(supplier, origin, held.clone()).await?.is_none()
        {
            step.create(supplier, ()).await?;
            is_recovered = !step.has_created::<Decision>();
        }
        let settled = match (self.goal, &held) {
            (Goal::Absent, Some(_)) => None,
            (Goal::Declared | Goal::Released | Goal::Absent, _) => step.change(supplier, &self.reference(), self.key, None).await?.observed.found,
        };
        if let (Goal::Released | Goal::Absent, Some(held)) = (self.goal, &held) {
            step.remove(supplier, held).await?;
        }
        let Some(found) = settled else { return Ok(None) };
        let object = self.record(step, &found).await?;
        let provenance = match self.declaration.origin {
            Origin::Create if found.observed.is_default() => Provenance::Default,
            Origin::Create if is_recovered => Provenance::Recovered,
            Origin::Create | Origin::Existing(_) | Origin::Adopt { .. } => Provenance::Declared,
        };
        Ok(Some((object, provenance)))
    }

    async fn record<R: Resources<Error: From<ProviderError>>>(&self, step: &Step<'_, R>, found: &Observation<Resource>) -> Result<ObjectReference, R::Error> {
        let Declaration { origin, owner, .. } = self.declaration;
        let owner = (!matches!(origin, Origin::Existing(_))).then_some(owner);
        let recording = async { typed!(self, |supplier, _asked| supplier.record(&decoded(Some(found)).ok_or_else(|| self.refuse(Refusal::Replaced))?, owner).await) };
        Ok(step.bounded(recording).await??)
    }
}

#[async_trait]
impl Scope for PlannedPart<'_> {
    fn provider(&self) -> Provider { self.networks.provider() }
    fn location(&self) -> &Location { if self.key.part == Part::Network { self.networks.location() } else { const { &Location { .. } } } }
    fn limits(&self) -> Limits { self.networks.limits() }
    async fn account(&self) -> Result<Option<String>, ProviderError> { self.networks.account().await }
    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> { self.networks.progress(receipt).await }
}

#[async_trait]
impl Supplier<Decision> for PlannedPart<'_> {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, ..typed!(self, |supplier, _asked| supplier.guarantees()) } }
    fn list(&self) -> Discovery<'_, Decision> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Decision>>, ProviderError> {
        let (decision, own) = (self.decide(self.read().await?)?, self.reference().identity);
        let (identity, owner) = match (lookup, &decision.found) {
            (Lookup::Id(id), _) if id == own.id => (own, None),
            (Lookup::Id(_), Some(found)) => (found.identity.clone(), None),
            (Lookup::Owner(owner), Some(found)) => (found.identity.clone(), Some(Owner::Request(owner))),
            (Lookup::Id(_) | Lookup::Owner(_), None) => return Ok(None),
        };
        let location = decision.found.as_ref().map_or_default(|found| found.location.clone());
        Ok(Some(Observation { location, ..Observation::new(identity.id, identity.immutable, owner, decision.found.is_some().into(), decision) }))
    }

    async fn create(&self, (): <Decision as zirbana_accounts::Resource>::Request<'_>, request: Uuid) -> Result<Submission, ProviderError> { self.submit(&self.decide(None)?, request).await }

    async fn apply(&self, part: &Observation<Decision>, _: &<Decision as zirbana_accounts::Resource>::Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        self.submit(&part.observed, request).await.map(Operation::from)
    }

    async fn delete(&self, part: &Observation<Decision>, request: Uuid) -> Result<Operation, ProviderError> { self.submit(&part.observed, request).await.map(Operation::from) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn traverse<Node: Clone + Ord, Work: Future<Output = Result<Option<(ResourceKey, Observation<Resource>)>, ProviderError>>>(
    mut waiting: BTreeMap<Node, BTreeSet<Node>>,
    mut known: Observed,
    limit: NonZero<usize>,
    work: impl Fn(Node, Observed) -> Work,
) -> Result<Observed, ProviderError> {
    let (mut running, mut failure) = (FuturesUnordered::new(), None);
    loop {
        let ready = waiting.extract_if(.., |_, needed| needed.is_empty()).take(limit.get() - running.len());
        running.extend(ready.map(|(node, _)| work(node.clone(), known.clone()).map(move |outcome| (node, outcome))));
        match running.next().await {
            Some((node, Ok(found))) => {
                known.extend(found);
                waiting.values_mut().for_each(|needed| _ = needed.remove(&node));
            }
            Some((_, Err(error))) => failure = failure.or(Some(error)),
            None => break,
        }
    }
    failure.map_or(Ok(known), Err)
}

fn decoded<T: TryFrom<Resource>>(found: Option<&Observation<Resource>>) -> Option<Observation<T>> {
    let found = found?.clone();
    Some(Observation { observed: T::try_from(found.observed).ok()?, ..found })
}

fn noted(comparison: Comparison, refusal: Option<Refusal>, difference: Option<Difference>) -> Comparison {
    Comparison { refusal: refusal.or(comparison.refusal), differences: comparison.differences.into_iter().chain(difference).collect(), ..comparison }
}

fn removal<T: zirbana_accounts::Resource>(native: &Observation<T>) -> (Option<Action>, Comparison) {
    let status = T::removal(native);
    ((status != SyncStatus::Synced).then_some(Action::Remove), Comparison::of(status, Difference::new("resource", Value::Null, native)))
}

impl Topology {
    pub fn part(&self, key: &ResourceKey) -> Option<PartSpec> { self.declaration(key, Observed::NOTHING)?.spec }
    pub fn dependencies(&self, key: &ResourceKey) -> BTreeSet<ResourceKey> { self.declaration(key, Observed::NOTHING).map_or_default(|declaration| declaration.needed) }

    pub(crate) fn declaration<'topology>(&'topology self, key: &ResourceKey, observed: &'topology Observed) -> Option<Declaration<'topology>> {
        let network = self.networks.get(&key.network)?;
        let Declared { spec, peers, .. } = network;
        let beside = |part: Part| key.beside(part);
        let native = |part: Part| observed.get(&beside(part));
        let id = |part: Part| native(part).map(|found| found.identity.id.as_str());
        let derived = |part: &Part| Uuid::new_v5(&spec.owner, part.to_string().as_bytes());
        let (inside, owner, guard) = (id(Part::Network), derived(&key.part), spec.ingress.iter().map(|_| Part::Firewall));
        let declaration = match &key.part {
            Part::Network => {
                let stated = PartSpec::Network { prefixes: spec.prefixes.clone(), ipv6: spec.ipv6 };
                Declaration { origin: &spec.origin, owner: spec.owner, spec: Some(stated), request: Request::Network(Some(spec)), .. }
            }
            Part::Subnet(prefix) => {
                let SubnetSpec { origin, location, ipv6, .. } = spec.subnets.get(prefix)?;
                let request = inside.map(|network| SubnetRequest { network, prefix: *prefix, ipv6: *ipv6, keeps_ipv6: matches!(origin, Origin::Existing(_)), location: location.as_deref() });
                let stated = PartSpec::Subnet { location: location.clone(), ipv6: *ipv6 };
                Declaration { origin, owner, spec: Some(stated), request: Request::Subnet(request), is_located: location.is_some(), .. }
            }
            Part::Firewall | Part::Ingress => {
                let (closes, owner, stated) = (key.part == Part::Ingress, derived(&Part::Firewall), self.ingress(&key.network));
                let declared = spec.subnets.iter().filter(|_| spec.ingress.is_some());
                let (subnets, planned): (Vec<_>, BTreeSet<_>) = declared.partition_map(|(prefix, subnet)| match native(Part::Subnet(*prefix)) {
                    Some(found) => Either::Left((*prefix, found)),
                    None => Either::Right(subnet.location.as_deref()),
                });
                let completeness = if planned.is_empty() { Completeness::Whole } else { Completeness::Partial };
                let ranges = subnets.into_iter().flat_map(|(prefix, found)| {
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
                    planned,
                    private: ranges.iter().filter(|(.., is_translated)| *is_translated).map(|(range, ..)| *range).collect(),
                    ingress: stated.clone().unwrap_or_else(|| self.internal_ingress(&key.network).filter(is_open).collect()),
                    internet: network.reaches_internet(),
                    closes,
                });
                let needed = if closes { [beside(Part::Firewall)].into() } else { spec.subnets.keys().copied().map(Part::Subnet).map(beside).collect() };
                let stated = stated.filter(|_| !closes).map(|ingress| PartSpec::Firewall { ingress });
                Declaration { owner, needed, spec: stated, request: Request::Firewall(request), completeness, .. }
            }
            Part::NatGateway(prefix) => {
                let SubnetSpec { location, nat, .. } = spec.subnets.get(prefix)?;
                let NatSpec { origin, uplink, size, addresses, timeouts } = nat.as_ref()?;
                let place = match uplink {
                    Some(range) => id(Part::Subnet(*range)).map(Some),
                    None if *origin == Origin::Create => Some(None),
                    None => Some(observed.get(key).and_then(|found| found.observed.try_as_nat_gateway_ref()?.uplink.as_deref())),
                };
                let request = inside.zip(native(Part::Subnet(*prefix))).zip(place).map(|((network, subnet), uplink)| {
                    let zone = subnet.location.zone.as_deref();
                    NatGatewayRequest { network, subnet: &subnet.identity.id, zone, uplink, size: *size, addresses, timeouts: *timeouts }
                });
                let exit = uplink.filter(|range| !network.routes(*range).is_empty()).map(Part::RouteTable);
                let needed = guard.chain([Part::Subnet(*prefix)]).chain(uplink.map(Part::Subnet)).chain(exit).map(beside).collect();
                let stated = PartSpec::NatGateway { uplink: *uplink, size: *size, addresses: addresses.clone(), timeouts: *timeouts };
                Declaration { origin, owner, needed, spec: Some(stated), request: Request::NatGateway(request), is_located: location.is_some(), .. }
            }
            Part::Peering(remote) => {
                let peer_owner = self.spec(remote)?.owner;
                let accepts = key.network < *remote;
                let far = |part: Part| ResourceKey { part, network: remote.clone() };
                let request = inside.zip(observed.get(&far(Part::Network))).and_then(|(network, far)| {
                    let peer = far.observed.try_as_network_ref()?;
                    Some(PeeringRequest { network, remote: &far.identity.id, peer, accepts })
                });
                let owner = Uuid::new_v5(&spec.owner.min(peer_owner), spec.owner.max(peer_owner).as_bytes());
                let needed = iter::once(Part::Network).chain(accepts.then(|| Part::Peering(key.network.clone()))).map(far).collect();
                Declaration { owner, needed, spec: peers.contains(remote).then_some(PartSpec::Peering), request: Request::Peering(request), .. }
            }
            Part::IpForwarding(name) => {
                let (subnet, machine) = (spec.subnet_of(name).map(Part::Subnet), self.machines.get(name));
                let request = inside.zip(subnet.clone().and_then(id)).zip(machine).map(|((network, subnet), machine)| IpForwardingRequest { network, subnet, machine });
                let owner = machine.and_then(|machine| machine.owner).unwrap_or(owner);
                let completeness = if machine.is_some() { Completeness::Whole } else { Completeness::Vacant };
                let stated = subnet.as_ref().map(|_| PartSpec::IpForwarding);
                Declaration { owner, needed: subnet.into_iter().map(beside).collect(), spec: stated, request: Request::IpForwarding(request), completeness, .. }
            }
            Part::RouteTable(prefix) => {
                let (SubnetSpec { machines, .. }, stated) = (spec.subnets.get(prefix)?, network.routes(*prefix));
                let (routes, left): (BTreeMap<_, _>, Vec<_>) =
                    stated.iter().partition_map(|(destination, target)| match target.as_ref().map(|target| observed.next_hop(&key.network, *prefix, *destination, target)) {
                        Some(None) => Either::Right((*destination, target)),
                        next_hop => Either::Left((*destination, next_hop.flatten())),
                    });
                let is_deferred = |(_, target): &(_, &Option<RouteTarget>)| matches!(target, Some(RouteTarget::Machine(machine)) if !self.machines.contains_key(machine));
                let completeness = match (left.iter().all(is_deferred), routes.values().any(Option::is_some)) {
                    (false, _) => Completeness::Partial,
                    (true, true) => Completeness::Whole,
                    (true, false) => Completeness::Vacant,
                };
                let (unresolved, members) = (left.into_iter().map(|(destination, _)| destination).collect(), machines.iter().filter_map(|machine| self.machines.get(machine)).collect());
                let request = inside.zip(id(Part::Subnet(*prefix))).map(|(network, subnet)| RouteTableRequest { owner, network, subnet, routes, unresolved, members });
                let targets = stated.iter().filter_map(|(destination, target)| Some((*destination, target.clone()?))).collect::<BTreeMap<_, _>>();
                let needed = guard.chain([Part::Subnet(*prefix)]).chain(targets.values().map(|target| target.part(*prefix))).map(beside).collect();
                Declaration { owner, needed, spec: Some(PartSpec::RouteTable { routes: targets }), request: Request::RouteTable(request), completeness, .. }
            }
        };
        let whole = (key.part != Part::Network).then_some(Part::Network);
        Some(Declaration { network: inside, needed: declaration.needed.into_iter().chain(whole.map(beside)).collect(), ..declaration })
    }

    fn planned<'topology>(&'topology self, key: &'topology ResourceKey, goal: Goal, observed: &'topology Observed) -> Option<PlannedPart<'topology>> {
        Some(PlannedPart { key, goal, networks: self.supplier(&key.network)?, declaration: self.declaration(key, observed)? })
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, keys: impl IntoIterator<Item = ResourceKey>) -> Result<Observed, ProviderError> {
        let (mut unread, mut remaining) = (BTreeMap::new(), keys.into_iter().collect::<BTreeSet<_>>());
        while let Some(key) = remaining.pop_first() {
            let needed = self.dependencies(&key);
            remaining.extend(needed.iter().filter(|needed| !unread.contains_key(*needed)).cloned());
            unread.insert(key, needed);
        }
        let limit = self.networks.keys().filter_map(|network| Some(self.supplier(network)?.limits().concurrency)).min().unwrap_or(NonZero::<usize>::MIN);
        let read = async |key: ResourceKey, known: Observed| {
            let found = match self.planned(&key, Goal::Declared, &known) {
                _ if key.part == Part::Ingress => known.get(&key.beside(Part::Firewall)).cloned(),
                Some(part) => part.read().await?,
                None => None,
            };
            Ok::<_, ProviderError>(found.map(|found| (key, found)))
        };
        traverse(unread, Observed::default(), limit, read).await
    }

    pub async fn recorded(&self, key: &ResourceKey, object: Option<&ObjectReference>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let observed = self.observe([key.clone()]).await?;
        let Some(part) = self.planned(key, Goal::Absent, &observed) else { return Ok(None) };
        let found = (&part as &dyn Supplier<Decision>).recorded(&part.held(object).unwrap_or_else(|| part.reference())).await?;
        Ok(found.and_then(|part| part.observed.found))
    }

    // --- [COMPARISON]

    pub fn compare(&self, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> impl Iterator<Item = (ResourceKey, Option<Action>, Comparison)> {
        let ranges = observed.iter().filter_map(|(key, found)| Some((found.identity.id.as_str(), json!(key.part.try_as_subnet_ref()?)))).collect::<BTreeMap<_, _>>();
        keys.into_iter().filter_map(move |key| {
            let (action, comparison) = self.planned(&key, Goal::Declared, observed)?.compare(observed.get(&key));
            let told = |value: Value| value.as_str().and_then(|id| ranges.get(id)).cloned().unwrap_or(value);
            let differences = comparison.differences.into_iter().map(|Difference { field, desired, observed }| Difference { field, desired: told(desired), observed: told(observed) });
            Some((key, action, Comparison { differences: differences.collect(), ..comparison }))
        })
    }

    pub fn changes(&self, network: &str, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> { self.due(Goal::Declared, self.keys_of(network), observed) }

    pub async fn check_gateways(&self, network: &str, observed: &Observed) -> Result<(), ProviderError> {
        let Some(Declared { account: Some(account), spec, .. }) = self.networks.get(network) else { return Ok(()) };
        let zones = self.compare(self.keys_of(network), observed).filter(|(_, action, _)| *action == Some(Action::Create)).filter_map(|(key, ..)| {
            let Part::NatGateway(prefix) = key.part else { return None };
            let place = spec.subnets.get(&prefix)?.nat.as_ref()?.uplink.unwrap_or(prefix);
            let found = observed.get(&key.beside(Part::Subnet(place))).and_then(|found| found.location.zone.clone());
            Some(found.or_else(|| spec.subnets.get(&place)?.location.clone()))
        });
        join_all(zones.collect::<BTreeSet<_>>().iter().map(|zone| account.check_gateway_zone(zone.as_deref()))).await.into_iter().collect()
    }

    pub(crate) fn due(&self, goal: Goal, keys: impl IntoIterator<Item = ResourceKey>, observed: &Observed) -> Result<Vec<(ResourceKey, Action)>, ProviderError> {
        let decided = keys.into_iter().filter_map(|key| {
            let decision = self.planned(&key, goal, observed)?.decide(observed.get(&key).cloned());
            decision.map(|decision| Some((key, decision.change?.0))).transpose()
        });
        decided.collect()
    }

    // --- [CHANGES]

    pub async fn settle<R: Resources>(&self, step: &mut Step<'_, R>, goal: Goal, keys: &[ResourceKey], object: Option<&ObjectReference>) -> Result<Option<(ObjectReference, Provenance)>, R::Error>
    where R::Error: From<ProviderError> {
        self.require(goal, keys.iter().map(|key| &key.network))?;
        let mut settled = None;
        for key in keys.iter().flat_map(|key| key.with_enclosed(goal)) {
            let observed = step.bounded(self.observe([key.clone()])).await??;
            if let Some(part) = self.planned(&key, goal, &observed) {
                settled = part.settle(step, object).await?;
            }
        }
        Ok(settled)
    }

    pub async fn reconcile_part(&self, key: &ResourceKey, goal: Goal, observed: &Observed, limit: Duration) -> Result<Option<Observation<Resource>>, ProviderError> {
        self.require(goal, [&key.network])?;
        let Some(part) = self.planned(key, goal, observed) else { return Ok(None) };
        let settled = (&part as &dyn Supplier<Decision>).change(&part.reference(), &key, Uuid::new_v4(), limit).await?;
        Ok(settled.observed.found)
    }
}
