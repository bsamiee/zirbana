use std::collections::BTreeMap;

use async_trait::async_trait;
use derive_more::Deref;
use futures::future::select_ok;
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Identity, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Recorded, Replay, Resource, Scope, Standing, Submission, Supplier};
use zirbana_provisioning::graph::Action;

use crate::resources;
use crate::topology::{Observed, ResourceKey, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Goal {
    Stated,
    Usable,
    Absent,
}

#[derive(Debug)]
pub struct Group<'topology> {
    topology: &'topology Topology,
    provider: Provider,
    keys: Vec<ResourceKey>,
    goal: Goal,
    known: Option<Observed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deref)]
#[serde(transparent)]
pub struct Members {
    #[deref]
    pub found: Observed,
    #[serde(skip)]
    around: Observed,
}

impl Members {
    #[must_use]
    pub fn is_default(&self) -> bool { self.found.values().any(|member| matches!(&member.observed, resources::Resource::Subnet(subnet) if subnet.default)) }
}

impl Resource for Members {
    type Request<'input> = ();
    type Change<'input> = ();

    fn compare(found: &Observation<Self>, (): &(), _: Provider) -> Standing { if found.ready { Standing::Settled } else { Standing::Differs } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'topology> Group<'topology> {
    #[must_use]
    pub fn new(topology: &'topology Topology, keys: impl IntoIterator<Item = ResourceKey>, goal: Goal) -> Option<Self> {
        let keys = keys.into_iter().collect_vec();
        Some(Self { topology, provider: topology.provider(&keys.first()?.network)?, keys, goal, known: None })
    }

    #[must_use]
    pub fn beside(self, known: Observed) -> Self { Self { known: Some(known), ..self } }

    #[must_use]
    pub fn recorded(&self, held: Option<Recorded>, request: Uuid) -> Recorded {
        let held = held.unwrap_or_else(|| Recorded { identity: named(&self.name()), owner: None });
        Recorded { owner: held.owner.or(Some(request)), ..held }
    }

    fn name(&self) -> String { self.keys.iter().join(" and ") }

    fn members(&self) -> impl Iterator<Item = ResourceKey> {
        let enclosed = self.keys.iter().filter(|_| self.goal == Goal::Absent && self.known.is_none()).filter_map(ResourceKey::enclosed);
        enclosed.chain(self.keys.iter().cloned())
    }

    async fn advance(&self, around: &Observed, request: Uuid) -> Result<Submission, ProviderError> {
        let next = self.topology.actions(self.goal, self.members(), around)?.into_iter().next();
        match next.as_ref().and_then(|(key, action)| Some((key, *action, self.topology.wanted(key, around)?))) {
            Some((key, action, wanted)) => wanted.send(action, around.get(key), Uuid::new_v5(&request, format!("{action} {key}").as_bytes())).await,
            None => Ok(Submission { id: None, operation: None }),
        }
    }
}

#[async_trait]
impl Scope for Group<'_> {
    fn provider(&self) -> Provider { self.provider }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let asked = self.keys.iter().filter_map(|key| self.topology.supplier(&key.network)).map(|networks| networks.status(operation));
        select_ok(asked).await.map(|(progress, _)| progress)
    }
}

#[async_trait]
impl Supplier<Members> for Group<'_> {
    fn list(&self) -> Discovery<'_, Members> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Members>>, ProviderError> {
        let around = self.topology.observe_beside(self.known.as_ref(), self.members()).await?;
        let due = self.topology.actions(self.goal, self.members(), &around)?.into_iter().collect::<BTreeMap<_, _>>();
        let held = self.members().filter(|key| self.goal != Goal::Absent || due.contains_key(key));
        let found = Observed(held.filter_map(|key| around.get(&key).cloned().map(|found| (key, found))).collect());
        if found.is_empty() && (self.goal == Goal::Absent || matches!(lookup, Lookup::Owner(_))) {
            return Ok(None);
        }
        let is_usable = |key: &ResourceKey| around.get(key).is_some_and(|member| member.ready) && matches!(due.get(key), None | Some(Action::Update));
        let ready = match self.goal {
            Goal::Stated => due.is_empty(),
            Goal::Usable => self.keys.iter().all(is_usable),
            Goal::Absent => false,
        };
        let native = found.iter().filter(|(key, _)| self.keys.contains(key)).exactly_one().ok().map(|(_, member)| member.identity.clone());
        let (identity, owner) = match lookup {
            Lookup::Id(id) if id == self.name() => (named(&id), None),
            Lookup::Id(id) => (native.unwrap_or_else(|| named(&id)), None),
            Lookup::Owner(owner) => (native.unwrap_or_else(|| named(&owner)), Some(Owner::Request(owner))),
        };
        Ok(Some(Observation::new(identity.id, identity.immutable, owner, ready, Members { found, around })))
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, (): <Members as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        self.advance(&self.topology.observe_beside(self.known.as_ref(), self.members()).await?, owner).await
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Members>, (): &<Members as Resource>::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        Ok(self.advance(&found.observed.around, request).await?.operation)
    }

    async fn delete(&self, found: &Observation<Members>, request: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(self.advance(&found.observed.around, request).await?.operation) }
}

fn named(name: &impl ToString) -> Identity { Identity { id: name.to_string(), immutable: name.to_string() } }
