use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, future::select_ok, stream};
use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Identity, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Recorded, Replay, Resource, Scope, Standing, Submission, Supplier};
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
}

impl Members {
    #[must_use]
    pub fn is_default(&self) -> bool { self.found.values().filter_map(|member| member.observed.try_as_subnet_ref()).any(|subnet| subnet.default) }
}

impl Resource for Members {
    type Request<'input> = ();
    type Change<'input> = ();

    fn compare(found: &Observation<Self>, (): &(), _: Provider) -> Standing { if found.ready { Standing::Settled } else { Standing::Differs } }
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
    pub fn recorded(&self, held: Option<Recorded>, request: Uuid) -> Recorded {
        let held = held.unwrap_or_else(|| Recorded { identity: identity_from_name(self.name()), owner: None, account: None, scope: None });
        Recorded { owner: held.owner.or(Some(request)), ..held }
    }

    fn name(&self) -> String { self.keys.iter().join(" and ") }

    fn members(&self) -> Vec<ResourceKey> { if self.goal == Goal::Absent && self.observations.is_empty() { self.keys.iter().flat_map(ResourceKey::removal_keys).collect() } else { self.keys.clone() } }

    async fn advance(&self, observations: &Observed, request: Uuid) -> Result<Submission, ProviderError> {
        let next = self.topology.actions(self.goal, self.members(), observations)?.into_iter().next();
        match next.as_ref().and_then(|(key, action)| Some((key, *action, self.topology.plan(key, observations)?))) {
            Some((key, action, wanted)) => wanted.send(action, observations.get(key), Uuid::new_v5(&request, format!("{action} {key}").as_bytes())).await,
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

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let asked = self.keys.iter().filter_map(|key| self.topology.supplier(&key.network)).map(|networks| networks.status(operation));
        select_ok(asked).await.map(|(progress, _)| progress)
    }
}

#[async_trait]
impl Supplier<Members> for Group<'_> {
    fn list(&self) -> Discovery<'_, Members> { stream::empty().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Members>>, ProviderError> {
        let members = self.members();
        let observations = self.topology.observe_with_cache(self.observations.clone(), members.iter().cloned()).await?;
        let due = self.topology.actions(self.goal, members.iter().cloned(), &observations)?.into_iter().collect::<BTreeMap<_, _>>();
        let held = members.into_iter().filter(|key| self.goal != Goal::Absent || due.contains_key(key));
        let found = Observed(held.filter_map(|key| observations.get(&key).cloned().map(|found| (key, found))).collect());
        let (asked, owner) = (lookup.to_string(), if let Lookup::Owner(owner) = lookup { Some(Owner::Request(owner)) } else { None });
        if found.is_empty() && (self.goal == Goal::Absent || owner.is_some()) {
            return Ok(None);
        }
        let is_usable = |key: &ResourceKey| observations.get(key).is_some_and(|member| member.ready) && matches!(due.get(key), None | Some(Action::Update));
        let ready = match self.goal {
            Goal::Usable => self.keys.iter().all(is_usable),
            Goal::Stated | Goal::Absent => due.is_empty(),
        };
        let native = self.keys.as_array::<1>().and_then(|[key]| found.get(key)).filter(|_| asked != self.name());
        let location = native.map_or_default(|member| member.location.clone());
        let Identity { id, immutable } = native.map_or_else(|| identity_from_name(asked), |member| member.identity.clone());
        Ok(Some(Observation { location, ..Observation::new(id, immutable, owner, ready, Members { found, observations }) }))
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, (): <Members as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        self.advance(&self.topology.observe_with_cache(self.observations.clone(), self.members()).await?, owner).await
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Members>, (): &<Members as Resource>::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        Ok(self.advance(&found.observed.observations, request).await?.operation)
    }

    async fn delete(&self, found: &Observation<Members>, request: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(self.advance(&found.observed.observations, request).await?.operation) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identity_from_name(name: String) -> Identity { Identity { id: name.clone(), immutable: name } }
