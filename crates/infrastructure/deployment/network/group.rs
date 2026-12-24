use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Operation, Progress, ProviderError, Submission};
use zirbana_virtual_networks::resources::Resource as Native;
use zirbana_virtual_networks::topology::{Action, Observed, Part, ResourceKey, Topology};

use crate::DeploymentError;
use crate::provisioning::{Resource, Steps, submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Goal {
    Stated,
    Usable,
    Absent,
}

pub(super) struct Group<'topology> {
    pub topology: &'topology Topology,
    pub keys: Vec<ResourceKey>,
    pub identity: Option<Identity>,
    pub goal: Goal,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(super) struct Held {
    #[serde(skip)]
    pub identity: Identity,
    #[serde(skip)]
    around: Observed,
    members: Observed,
}

impl Held {
    pub(super) fn is_default(&self) -> bool { self.members.values().any(|found| matches!(&found.observed, Native::Subnet(subnet) if subnet.default)) }
}

impl Resource for Held {
    fn identity(&self) -> Identity { self.identity.clone() }

    fn failure(&self) -> Option<&str> { self.members.values().find_map(|found| found.failure.as_deref()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Group<'_> {
    pub(super) async fn read(&self) -> Result<Option<Held>, DeploymentError> {
        let around = self.topology.observe(self.keys.iter().cloned()).await?;
        let is_present = |key: &ResourceKey| self.goal != Goal::Absent || !self.topology.is_absent(key, &around, around.get(key));
        let members = self.keys.iter().filter(|key| is_present(key)).filter_map(|key| Some((key.clone(), around.get(key)?.clone()))).collect::<Observed>();
        let first = members.iter().next().map(|(key, found)| match &key.part {
            Part::Firewall | Part::Ingress(_) => around.get(&ResourceKey { part: Part::Network, network: key.network.clone() }).unwrap_or(found).identity.clone(),
            _ => found.identity.clone(),
        });
        let identity = first.map(|identity| self.identity.clone().unwrap_or(identity));
        Ok(identity.map(|identity| Held { identity, around, members }))
    }

    pub(super) fn is_reached(&self, held: Option<&Held>) -> bool {
        let actions = |found: &Held| self.keys.iter().map(|key| self.topology.action(key, &found.around, found.around.get(key))).collect::<Result<Vec<_>, _>>();
        match self.goal {
            Goal::Absent => held.is_none(),
            Goal::Stated => held.is_some_and(|held| actions(held).is_ok_and(|actions| actions.iter().all(Option::is_none))),
            Goal::Usable => held.filter(|held| held.members.values().all(|found| found.ready)).is_some_and(|held| {
                let is_usable = |action: &Option<Action>| matches!(action, None | Some(Action::Update));
                actions(held).is_ok_and(|actions| actions.iter().all(is_usable))
            }),
        }
    }

    async fn send(&self, held: Option<&Held>, request: Uuid) -> Result<Submission, DeploymentError> {
        if self.goal == Goal::Absent {
            return Ok(match held.and_then(|held| Some((held, held.members.iter().next()?))) {
                Some((held, (key, found))) => self.topology.delete(key, &held.around, found, request).await?,
                None => submission(None, None),
            });
        }
        let around = self.topology.observe(self.keys.iter().cloned()).await?;
        for key in &self.keys {
            let found = around.get(key);
            if self.topology.action(key, &around, found)?.is_some() {
                return Ok(self.topology.apply(key, &around, found, request).await?);
            }
        }
        Ok(submission(None, None))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let mut answer = Ok(Progress::Expired);
        for key in &self.keys {
            answer = self.topology.status(key, operation).await;
            if answer.is_ok() {
                break;
            }
        }
        answer
    }

    pub(super) fn steps(
        &self,
    ) -> Steps<
        impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<Held>, DeploymentError>,
        impl Fn(Option<&Held>, Uuid) -> bool,
        impl AsyncFn(Option<&Held>, Uuid) -> Result<Submission, DeploymentError>,
        impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
    > {
        Steps::of(
            async |_: Option<Lookup<'_>>| self.read().await,
            |held, _| self.is_reached(held),
            async |held, request| self.send(held, request).await,
            async |operation| self.status(operation).await,
        )
    }
}
