use async_trait::async_trait;
use futures::{StreamExt, future::select_ok, stream};
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Discovery, Identity, Location, Lookup, ObjectReference, Observation, Operation, Owner, Progress, Provider, ProviderError, Replay, Resource, Scope, Submission, Supplier,
};
use zirbana_provisioning::graph::Action;

use crate::networks::Networks;
use crate::topology::{Observed, Part, ResourceKey, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    Stated,
    Usable,
    Absent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Members {
    pub found: Observed,
    #[serde(skip)]
    observations: Observed,
    #[serde(skip)]
    next: Option<(ResourceKey, Action)>,
    #[serde(skip)]
    comparison: Comparison,
}

impl Members {
    #[must_use]
    pub fn is_default(&self) -> bool { self.found.values().filter_map(|member| member.observed.try_as_subnet_ref()).any(|subnet| subnet.default) }
}

impl Resource for Members {
    type Request<'input> = ();
    type Change<'input> = ();

    fn compare(found: &Observation<Self>, (): &(), _: Provider, (): ()) -> Comparison { found.observed.comparison.clone() }
}

#[derive(Debug)]
pub struct Group<'topology> {
    topology: &'topology Topology,
    networks: &'topology dyn Networks,
    keys: Vec<ResourceKey>,
    goal: Goal,
    pub(crate) observations: Observed,
}

impl<'topology> Group<'topology> {
    #[must_use]
    pub fn new(topology: &'topology Topology, keys: impl IntoIterator<Item = ResourceKey>, goal: Goal) -> Option<Self> {
        let keys = keys.into_iter().collect_vec();
        Some(Self { topology, networks: topology.supplier(&keys.first()?.network)?, keys, goal, observations: Observed::default() })
    }

    #[must_use]
    pub fn recorded(&self, held: Option<ObjectReference>, request: Uuid) -> ObjectReference {
        let held = held.unwrap_or_else(|| ObjectReference { identity: identity_from_name(self.name()), owner: None, account: None, scope: None });
        ObjectReference { owner: held.owner.or(Some(request)), ..held }
    }

    fn name(&self) -> String { self.keys.iter().join(" and ") }

    fn members(&self) -> Vec<ResourceKey> { if self.goal == Goal::Absent && self.observations.is_empty() { self.keys.iter().flat_map(ResourceKey::removal_keys).collect() } else { self.keys.clone() } }

    pub async fn current(&self) -> Result<Option<Observation<Members>>, ProviderError> { self.observation(None).await }

    async fn observation(&self, lookup: Option<Lookup<'_>>) -> Result<Option<Observation<Members>>, ProviderError> {
        let members = self.inspect().await?;
        let owner = match lookup {
            Some(Lookup::Owner(request)) => Some(Owner::Request(request)),
            _ => None,
        };
        if members.found.is_empty() && (self.goal == Goal::Absent || owner.is_some() || lookup.is_none()) {
            return Ok(None);
        }
        let native = self.keys.as_array::<1>().and_then(|[key]| members.found.get(key)).filter(|_| !matches!(lookup, Some(Lookup::Id(id)) if id == self.name()));
        let location = native.map_or_default(|member| member.location.clone());
        let Identity { id, immutable } = native.map_or_else(|| identity_from_name(self.name()), |member| member.identity.clone());
        Ok(Some(Observation { location, ..Observation::new(id, immutable, owner, members.next.is_none(), members) }))
    }

    async fn inspect(&self) -> Result<Members, ProviderError> {
        let keys = self.members();
        let observations = self.topology.observe_with_cache(self.observations.clone(), keys.iter().cloned(), &Observed::default()).await?;
        let due = self.topology.actions(self.goal, keys.iter().cloned(), &observations)?;
        let action = |key: &ResourceKey| due.iter().find(|(part, ..)| part == key).map(|(_, action, _)| *action);
        let retained = keys.into_iter().filter(|key| self.goal != Goal::Absent || action(key).is_some());
        let found = Observed(retained.filter_map(|key| Some((key.clone(), observations.get(&key)?.clone()))).collect());
        let usable = |key: &ResourceKey| found.get(key).is_some_and(|member| member.ready) && matches!(action(key), None | Some(Action::Update));
        let next = due.first().filter(|_| self.goal != Goal::Usable || !self.keys.iter().all(usable));
        let is_changing = next.is_some_and(|(_, _, comparison)| comparison.is_changing);
        let next = next.map(|(key, action, _)| (key.clone(), *action));
        let differences = due.into_iter().filter(|_| next.is_some()).flat_map(|(key, _, comparison)| {
            comparison.differences.into_iter().map(move |mut difference| {
                if self.keys.len() > 1 {
                    difference.field = format!("{key}.{}", difference.field).into();
                }
                difference
            })
        });
        let comparison = Comparison { differences: differences.collect(), is_changing, ..Comparison::default() };
        Ok(Members { found, observations, next, comparison })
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

    async fn progress(&self, receipt: &zirbana_accounts::OperationReceipt) -> Result<Progress, ProviderError> {
        let asked = self.keys.iter().filter_map(|key| self.topology.supplier(&key.network)).map(|networks| networks.progress(receipt));
        select_ok(asked).await.map(|(progress, _)| progress)
    }
}

#[async_trait]
impl Supplier<Members> for Group<'_> {
    fn list(&self) -> Discovery<'_, Members> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Members>>, ProviderError> { self.observation(Some(lookup)).await }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, (): <Members as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { self.advance(&self.inspect().await?, owner).await }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Members>, (): &<Members as Resource>::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        Ok(self.advance(&found.observed, request).await?.operation)
    }

    async fn delete(&self, found: &Observation<Members>, request: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(self.advance(&found.observed, request).await?.operation) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identity_from_name(name: String) -> Identity { Identity { id: name.clone(), immutable: name } }
