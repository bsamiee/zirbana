use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_postgres::replication::{Loss, Position, Promotion, Quorum};
use zirbana_state::StateFailure;

use super::availability::Evidence;
use super::work::Rewrite;
use super::{Claim, Snapshot};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replication {
    pub writer: Id<{ Kind::Machine }>,
    pub system: u64,
    pub timeline: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quorum: Option<Quorum>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failovers: Vec<Failover>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Failover {
    pub former: Id<{ Kind::Machine }>,
    #[schemars(with = "String")]
    pub divergence: Position,
    pub loss: Loss,
    pub evidence: Evidence,
    #[schemars(with = "String")]
    pub at: Timestamp,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReplicationClaim<'claim>(pub(super) &'claim Claim);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITERS]

impl Replication {
    #[must_use]
    pub const fn new(writer: Id<{ Kind::Machine }>, Position { system, timeline, .. }: Position) -> Self { Self { writer, system, timeline, quorum: None, failovers: Vec::new() } }

    #[must_use]
    pub fn promoted(self, writer: Id<{ Kind::Machine }>, Promotion { end, position, loss, .. }: &Promotion, evidence: Evidence, at: Timestamp) -> Self {
        let failover = Failover { former: self.writer, divergence: *end, loss: *loss, evidence, at };
        Self { writer, timeline: position.timeline, quorum: None, failovers: self.failovers.into_iter().chain([failover]).collect(), ..self }
    }
}

impl Snapshot {
    pub(crate) fn is_replicated(&self, instance: &Instance<Hosting>) -> bool {
        instance.hosting.machines().nth(1).is_some() || self.services.members(instance.name()).any(|server| server.member.slot.is_some())
    }

    pub(crate) fn is_routed(&self, instance: &Instance<Hosting>) -> bool { instance.hosting.engine() == Some(ServiceEngine::Postgres) && self.is_replicated(instance) }

    pub(crate) fn is_written_on(&self, instance: &Instance<Hosting>, machine: &Id<{ Kind::Machine }>) -> bool { self.writer_of(instance) == Some(machine) }
}

// --- [CLAIMS]

impl ReplicationClaim<'_> {
    pub(crate) async fn begin(self, instance: Address, writer: &Id<{ Kind::Machine }>, position: Position) -> Result<(), StateFailure> {
        let beginning = self.0.update(|state| {
            let known = state.writers.remove(&instance).filter(|known| known.system == position.system);
            state.writers.insert(instance, known.unwrap_or_else(|| Replication::new(writer.clone(), position)));
            Ok::<_, StateFailure>(())
        });
        beginning.await
    }

    pub(crate) async fn promote(self, instance: &Address, writer: &Id<{ Kind::Machine }>, (promotion, evidence): (&Promotion, &Evidence)) -> Result<(), StateFailure> {
        let recording = self.0.update(|state| {
            let replaced = state.writers.get_mut(instance).filter(|replication| replication.writer != *writer);
            replaced.into_iter().for_each(|replication| *replication = replication.clone().promoted(writer.clone(), promotion, evidence.clone(), Timestamp::now()));
            Ok::<_, StateFailure>(())
        });
        recording.await
    }

    pub(crate) async fn record_quorum(self, instance: &Address, quorum: Quorum) -> Result<(), StateFailure> {
        let recording = self.0.update(|state| {
            if let Some(replication) = state.writers.get_mut(instance) {
                replication.quorum = Some(quorum);
            }
            Ok::<_, StateFailure>(())
        });
        recording.await
    }
}

impl Claim {
    pub(crate) async fn replicating<T>(&self, instances: &BTreeSet<Address>, work: impl AsyncFnOnce(ReplicationClaim<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let operations = instances.iter().map(Address::operation).filter(|operation| !self.writes(operation)).collect::<BTreeSet<_>>();
        if operations.is_empty() {
            return work(ReplicationClaim(self)).await;
        }
        let claim = self.beside(operations).await?;
        let worked = Box::pin(work(ReplicationClaim(&claim))).await;
        claim.finish(worked).await
    }

    pub(crate) async fn forget_writers(&self) -> Result<(), DeploymentError> {
        let state = self.with_current_writers().await?;
        let left = state.writers.keys().filter(|instance| state.services.server(instance).is_none()).cloned().collect::<BTreeSet<_>>();
        let forgetting = self.replicating(&left, async |replicating| {
            let forgotten = replicating.0.update(|state| {
                state.writers.retain(|instance, _| !left.contains(instance));
                Ok::<_, StateFailure>(())
            });
            Ok(forgotten.await?)
        });
        forgetting.await
    }

    pub(crate) async fn with_current_writers(&self) -> Result<Arc<Snapshot>, StateFailure> {
        let state = self.state();
        if state.services.is_replicated() { self.current().await } else { Ok(state) }
    }
}
