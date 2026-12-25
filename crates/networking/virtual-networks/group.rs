use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Identity, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Recorded, Replay, Resource, Scope, Standing, Submission, Supplier};

use crate::resources;
use crate::topology::{Action, Observed, ResourceKey, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    identity: Identity,
    owner: Option<Uuid>,
    goal: Goal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Members {
    pub found: Observed,
    #[serde(skip)]
    pub is_reached: bool,
}

impl Members {
    #[must_use]
    pub fn is_default(&self) -> bool { self.found.values().any(|found| matches!(&found.observed, resources::Resource::Subnet(subnet) if subnet.default)) }
}

impl Resource for Members {
    type Request<'input> = ();
    type Change<'input> = ();

    fn compare(found: &Observation<Self>, (): &(), _: Provider) -> Standing { if found.observed.is_reached { Standing::Settled } else { Standing::Differs } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'topology> Group<'topology> {
    #[must_use]
    pub fn new(topology: &'topology Topology, keys: Vec<ResourceKey>, held: &Recorded, goal: Goal) -> Option<Self> {
        let provider = topology.provider(&keys.first()?.network)?;
        Some(Self { topology, provider, keys, identity: held.identity.clone(), owner: held.owner, goal })
    }

    fn is_met(&self, around: &Observed, key: &ResourceKey) -> Result<bool, ProviderError> {
        let found = around.get(key);
        let action = self.topology.action(key, around, found)?;
        Ok(match self.goal {
            Goal::Stated => action.is_none(),
            Goal::Usable => found.is_some_and(|found| found.ready) && matches!(action, None | Some(Action::Update)),
            Goal::Absent => false,
        })
    }

    async fn advance(&self, request: Uuid) -> Result<Submission, ProviderError> {
        let around = self.topology.observe(self.keys.iter().cloned()).await?;
        for key in &self.keys {
            let found = around.get(key);
            if self.topology.action(key, &around, found)?.is_some() {
                return self.topology.apply(key, &around, found, request).await;
            }
        }
        Ok(Submission { id: None, operation: None })
    }
}

#[async_trait]
impl Scope for Group<'_> {
    fn provider(&self) -> Provider { self.provider }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }
}

#[async_trait]
impl Supplier<Members> for Group<'_> {
    fn list(&self) -> Discovery<'_, Members> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Members>>, ProviderError> {
        let around = self.topology.observe(self.keys.iter().cloned()).await?;
        let is_present = |key: &ResourceKey| self.goal != Goal::Absent || !self.topology.is_absent(key, &around, around.get(key));
        let members = self.keys.iter().filter(|key| is_present(key)).filter_map(|key| Some((key.clone(), around.get(key)?.clone()))).collect::<Observed>();
        if members.is_empty() && (self.goal == Goal::Absent || matches!(lookup, Lookup::Owner(_))) {
            return Ok(None);
        }
        let met = self.keys.iter().map(|key| self.is_met(&around, key)).collect::<Result<BTreeSet<_>, _>>()?;
        let is_reached = !met.contains(&false);
        let identity = members.values().next().filter(|_| self.keys.len() == 1).map_or_else(|| self.identity.clone(), |found| found.identity.clone());
        let owner = match lookup {
            Lookup::Owner(owner) => Some(owner),
            Lookup::Id(_) => self.owner,
        };
        let failure = members.values().find_map(|found| found.failure.clone());
        let observed = Observation::new(identity.id, identity.immutable, owner.map(Owner::Request), is_reached, Members { found: members, is_reached });
        Ok(Some(Observation { failure, ..observed }))
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, (): <Members as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { self.advance(owner).await }

    async fn apply(&self, _: &Observation<Members>, (): &<Members as Resource>::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(self.advance(request).await?.operation) }

    async fn delete(&self, found: &Observation<Members>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let around = self.topology.observe(self.keys.iter().cloned()).await?;
        match found.observed.found.iter().next() {
            Some((key, member)) => Ok(self.topology.delete(key, &around, member, request).await?.operation),
            None => Ok(None),
        }
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let mut answer = Ok(Progress::Expired);
        for key in &self.keys {
            answer = self.topology.status(key, operation).await;
            if answer.is_ok() {
                return answer;
            }
        }
        answer
    }
}
