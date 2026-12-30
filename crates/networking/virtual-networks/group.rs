use async_trait::async_trait;
use futures::{StreamExt, future::select_ok, stream};
use itertools::Itertools;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Difference, Discovery, Guarantees, Idempotency, Identity, Location, Lookup, ObjectReference, Observation, Operation, OperationReceipt, Owner, Ownership, Progress, Provider,
    ProviderError, Resource, Scope, Submission, Supplier,
};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;

use crate::networks::Networks;
use crate::resources::{Firewall, IpForwarding, NatGateway, Network, Peering, RouteTable, Subnet};
use crate::topology::{Goal, Observed, Part, ResourceKey, Source, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Members {
    pub parts: Observed,
    #[serde(skip)]
    observations: Observed,
    #[serde(skip)]
    next: Option<(ResourceKey, Action)>,
    #[serde(skip)]
    comparison: Comparison,
}

impl Members {
    #[must_use]
    pub fn is_default(&self) -> bool { self.parts.values().filter_map(|member| member.observed.try_as_subnet_ref()).any(|subnet| subnet.default) }

    #[must_use]
    pub const fn is_settled(&self) -> bool { self.next.is_none() }
}

impl Resource for Members {
    type Request<'input> = ();
    type Change<'input> = ();

    const KIND: &'static str = "group of network resources";

    fn compare(observation: &Observation<Self>, (): &(), _: Provider, (): ()) -> Comparison { observation.observed.comparison.clone() }

    fn remainder(observation: &Observation<Self>) -> Value { json!(observation.observed) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    pub object: ObjectReference,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Declared,
    Default,
    Recovered,
}

#[derive(Debug)]
pub struct Group<'topology> {
    topology: &'topology Topology,
    networks: &'topology dyn Networks,
    keys: Vec<ResourceKey>,
    goal: Goal,
    known: Observed,
}

impl<'topology> Group<'topology> {
    #[must_use]
    pub fn new(topology: &'topology Topology, keys: impl IntoIterator<Item = ResourceKey>, goal: Goal) -> Option<Self> {
        let keys = keys.into_iter().collect_vec();
        Some(Self { topology, networks: topology.supplier(&keys.first()?.network)?, keys, goal, known: Observed::default() })
    }

    pub(crate) fn beside(self, known: Observed) -> Self { Self { known, ..self } }

    // --- [IDENTITY]

    fn identity(&self) -> Identity {
        let name = self.keys.iter().join(" and ");
        Identity { id: name.clone(), immutable: name }
    }

    pub(crate) fn reference(&self, owner: Uuid) -> ObjectReference { ObjectReference::new::<Members>(self.identity(), Some(owner)) }

    fn origin(&self) -> Option<Origin<'topology>> {
        let [key] = self.keys.as_array::<1>()?;
        let spec = self.topology.spec(&key.network)?;
        let (source, is_lasting) = match &key.part {
            Part::Network => (&spec.source, true),
            Part::Subnet(prefix) => (&spec.subnets.get(prefix)?.source, true),
            Part::NatGateway(prefix) => (&spec.subnets.get(prefix)?.nat.as_ref()?.source, false),
            Part::Firewall | Part::Ingress | Part::Peering(_) | Part::IpForwarding(_) | Part::RouteTable(_) => return None,
        };
        match source {
            Source::Create => is_lasting.then_some(Origin::Create),
            Source::Read(id) => Some(Origin::Existing(id)),
            Source::Adopt { id, mark } => Some(Origin::Adopt { id, owner: *mark }),
        }
    }

    fn identified(&self, object: Option<ObjectReference>) -> Option<ObjectReference> {
        object.filter(|_| self.origin().is_some()).map(|object| ObjectReference { kind: Members::KIND.into(), ..object })
    }

    // --- [CHANGES]

    pub async fn current(&self) -> Result<Option<Observation<Members>>, ProviderError> { Ok(self.present(None, self.inspect().await?)) }

    pub async fn recorded(&self, object: Option<ObjectReference>) -> Result<Option<Observation<Members>>, ProviderError> {
        match self.identified(object) {
            Some(object) => (self as &dyn Supplier<Members>).recorded(&object).await,
            None => self.current().await,
        }
    }

    pub async fn settle<R, E>(&self, step: &mut Step<'_, R, E>, current: Option<ObjectReference>) -> Result<Settlement, E>
    where
        R: Resources,
        E: From<Failure<R::Address, ProviderError>>,
        for<'outputs> &'outputs ObjectReference: TryFrom<&'outputs R::Outputs>,
    {
        let supplier: &dyn Supplier<Members> = self;
        let (request, mut is_recovered) = (step.request.id, false);
        let owner = match self.origin() {
            Some(origin) => {
                let obtained = step.obtain(supplier, origin, self.identified(current), async |step| {
                    let created = step.create(supplier, ()).await?;
                    is_recovered = !step.has_created::<Members>();
                    Ok(created)
                });
                obtained.await?.0.owner
            }
            None => current.and_then(|object| object.owner).or(Some(request)),
        };
        let settled = step.change(supplier, &self.reference(owner.unwrap_or(request)), (), None).await?.observed;
        let provenance = match self.origin() {
            Some(Origin::Create) if settled.is_default() => Provenance::Default,
            Some(Origin::Create) if is_recovered => Provenance::Recovered,
            _ => Provenance::Declared,
        };
        Ok(Settlement { object: self.record(step, settled, owner).await?, provenance })
    }

    async fn record<R: Resources, E>(&self, step: &Step<'_, R, E>, members: Members, owner: Option<Uuid>) -> Result<ObjectReference, Failure<R::Address, ProviderError>> {
        let (supplier, observation): (&dyn Supplier<Members>, _) = (self, self.observation(None, members));
        let object = step.bounded(supplier.record(&observation, owner)).await??;
        let kind = self.keys.as_array::<1>().map_or(Members::KIND, |[key]| key.part.kind());
        Ok(ObjectReference { kind: kind.into(), ..object })
    }

    pub async fn remove<R: Resources, E>(&self, step: &mut Step<'_, R, E>, object: Option<ObjectReference>) -> Result<(), Failure<R::Address, ProviderError>> {
        let supplier: &dyn Supplier<Members> = self;
        let object = self.identified(object).map(|object| ObjectReference { owner: object.owner.or(Some(step.request.id)), ..object });
        let group = self.reference(step.request.id);
        match (self.goal, object) {
            (Goal::Released, object) => {
                step.change(supplier, &group, (), None).await?;
                match object {
                    Some(object) => step.remove(supplier, &object).await,
                    None => Ok(()),
                }
            }
            (Goal::Absent | Goal::Declared, object) => step.remove(supplier, &object.unwrap_or(group)).await,
        }
    }

    // --- [OBSERVATION]

    fn observation(&self, owner: Option<Owner>, members: Members) -> Observation<Members> {
        let native = self.keys.as_array::<1>().and_then(|[key]| members.parts.get(key));
        let Identity { id, immutable } = native.map_or_else(|| self.identity(), |member| member.identity.clone());
        let location = native.map_or_default(|member| member.location.clone());
        let is_whole = self.keys.iter().all(|key| members.parts.contains_key(key));
        Observation { location, ..Observation::new(id, immutable, owner, is_whole, members) }
    }

    fn present(&self, owner: Option<Owner>, members: Members) -> Option<Observation<Members>> { (!members.parts.is_empty()).then(|| self.observation(owner, members)) }

    async fn inspect(&self) -> Result<Members, ProviderError> {
        let is_whole = self.goal == Goal::Absent && self.known.is_empty();
        let keys = if is_whole { self.keys.iter().flat_map(ResourceKey::removal_keys).collect() } else { self.keys.clone() };
        let observations = self.topology.observe_beside(self.known.clone(), keys.iter().cloned()).await?;
        let due = self.topology.actions(self.goal, keys.iter().cloned(), &observations)?;
        let is_part = |key: &ResourceKey| self.goal == Goal::Declared || due.iter().any(|(part, ..)| part == key);
        let parts = Observed(keys.iter().filter(|key| is_part(key)).filter_map(|key| Some((key.clone(), observations.get(key)?.clone()))).collect());
        let next = due.first().map(|(key, action, _)| (key.clone(), *action));
        let is_changing = due.first().is_some_and(|(_, _, comparison)| comparison.is_changing);
        let differences = due.into_iter().flat_map(|(key, _, comparison)| {
            let named = move |difference: Difference| if self.keys.len() > 1 { Difference { field: format!("{key}.{}", difference.field).into(), ..difference } } else { difference };
            comparison.differences.into_iter().map(named)
        });
        let comparison = Comparison { differences: differences.collect(), is_changing, ..Comparison::default() };
        Ok(Members { parts, observations, next, comparison })
    }

    async fn advance(&self, members: &Members, request: Uuid) -> Result<Submission, ProviderError> {
        let next = members.next.as_ref().and_then(|(key, action)| Some((key, *action, self.topology.plan(key, &members.observations)?)));
        match next {
            Some((key, action, order)) => order.send(action, members.observations.get(key), Uuid::new_v5(&request, format!("{action} {key}").as_bytes())).await,
            None => Ok(Submission { id: None, operation: None }),
        }
    }
}

#[async_trait]
impl Scope for Group<'_> {
    fn provider(&self) -> Provider { self.networks.provider() }

    fn location(&self) -> &Location {
        match self.keys.as_slice() {
            [ResourceKey { part: Part::Network, .. }] => self.networks.location(),
            _ => const { &Location { region: None, zone: None } },
        }
    }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.networks.account().await }

    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        let reports = self.keys.iter().filter_map(|key| self.topology.supplier(&key.network)).map(|networks| networks.progress(receipt));
        select_ok(reports).await.map(|(progress, _)| progress)
    }
}

#[async_trait]
impl Supplier<Members> for Group<'_> {
    fn guarantees(&self) -> Guarantees {
        let nothing = Observed::default();
        let ordered = self.keys.first().and_then(|key| Some(self.topology.plan(key, &nothing)?.guarantees().idempotency));
        Guarantees { ownership: Ownership::ReadOnly, idempotency: ordered.unwrap_or(Idempotency::None) }
    }

    fn list(&self) -> Discovery<'_, Members> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Members>>, ProviderError> {
        let (members, group) = (self.inspect().await?, self.identity());
        Ok(match lookup {
            Lookup::Id(id) if id == group.id => {
                let is_open = self.goal != Goal::Absent || !members.parts.is_empty();
                is_open.then(|| Observation { identity: group, ..self.observation(None, members) })
            }
            Lookup::Id(_) => self.present(None, members),
            Lookup::Owner(owner) => self.present(Some(Owner::Request(owner)), members),
        })
    }

    async fn create(&self, (): <Members as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { self.advance(&self.inspect().await?, owner).await }

    async fn apply(&self, observation: &Observation<Members>, (): &<Members as Resource>::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        Ok(self.advance(&observation.observed, request).await?.operation)
    }

    async fn delete(&self, observation: &Observation<Members>, request: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(self.advance(&observation.observed, request).await?.operation) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Part {
    const fn kind(&self) -> &'static str {
        match self {
            Self::Network => Network::KIND,
            Self::Subnet(_) => Subnet::KIND,
            Self::Firewall | Self::Ingress => Firewall::KIND,
            Self::NatGateway(_) => NatGateway::KIND,
            Self::Peering(_) => Peering::KIND,
            Self::IpForwarding(_) => IpForwarding::KIND,
            Self::RouteTable(_) => RouteTable::KIND,
        }
    }
}
