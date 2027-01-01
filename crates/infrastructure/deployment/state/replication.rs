use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::Timestamp;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::replication::{Loss, Position, Promotion, Quorum};
use zirbana_state::StateFailure;

use super::availability::Evidence;
use super::work::{Infrastructure, stored};
use super::{Claim, Snapshot};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[stored(schemars::JsonSchema)]
pub struct Replication {
    pub writer: Id<{ Kind::Machine }>,
    pub system: u64,
    pub timeline: u32,
    pub quorum: Option<Quorum>,
    pub failovers: Vec<Failover> = Vec::new(),
}

impl Replication {
    pub const fn new(writer: Id<{ Kind::Machine }>, Position { system, timeline, .. }: Position) -> Self { Self { writer, system, timeline, quorum: None, failovers: Vec::new() } }

    pub fn promoted(self, writer: Id<{ Kind::Machine }>, Promotion { end, position, loss, .. }: &Promotion, evidence: Evidence, at: Timestamp) -> Self {
        let failover = Failover { former: self.writer, divergence: *end, loss: *loss, evidence, at };
        Self { writer, timeline: position.timeline, quorum: None, failovers: self.failovers.into_iter().chain([failover]).collect(), ..self }
    }
}

#[stored(schemars::JsonSchema)]
pub struct Failover {
    pub former: Id<{ Kind::Machine }>,
    #[schemars(with = "String")]
    pub divergence: Position,
    pub loss: Loss,
    pub evidence: Evidence,
    #[schemars(with = "String")]
    pub at: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Loss, Position, Quorum }

impl Snapshot {
    pub(crate) fn is_replicated(&self, instance: &Instance<Hosting>) -> bool {
        instance.hosting.machines().nth(1).is_some() || self.services.members(instance.name()).any(|server| server.member.slot.is_some())
    }

    pub(crate) fn quorum(&self, instance: &Name) -> Option<&Quorum> { self.replication(instance)?.quorum.as_ref() }
    pub(crate) fn is_written_on(&self, instance: &Instance<Hosting>, machine: &Id<{ Kind::Machine }>) -> bool { self.writer_of(instance) == Some(machine) }
}

impl Claim {
    pub(crate) async fn with_current_writers(&self) -> Result<Arc<Snapshot>, StateFailure> {
        let state = self.state();
        if state.services.instances.values().any(|held| held.members.len() > 1) { self.current().await } else { Ok(state) }
    }

    pub(crate) async fn begin_replication(&self, instance: Address, writer: &Id<{ Kind::Machine }>, position: Position) -> Result<(), StateFailure> {
        let beginning = self.update(|state| {
            let known = state.writers.remove(&instance).filter(|known| known.system == position.system);
            state.writers.insert(instance, known.unwrap_or_else(|| Replication::new(writer.clone(), position)));
        });
        beginning.await
    }

    pub(crate) async fn promote_writer(&self, instance: &Address, writer: &Id<{ Kind::Machine }>, (promotion, evidence): (&Promotion, &Evidence)) -> Result<(), StateFailure> {
        let recording = self.update(|state| {
            let replaced = state.writers.get_mut(instance).filter(|replication| replication.writer != *writer);
            replaced.into_iter().for_each(|replication| *replication = replication.clone().promoted(writer.clone(), promotion, evidence.clone(), Timestamp::now()));
        });
        recording.await
    }

    pub(crate) async fn record_quorum(&self, instance: &Address, quorum: Quorum) -> Result<(), StateFailure> {
        let recording = self.update(|state| {
            if let Some(replication) = state.writers.get_mut(instance) {
                replication.quorum = Some(quorum);
            }
        });
        recording.await
    }

    pub(crate) async fn forget_writers(&self) -> Result<(), DeploymentError> {
        let state = self.with_current_writers().await?;
        let left = state.writers.keys().filter(|instance| state.services.server(instance).is_none()).cloned().collect::<BTreeSet<_>>();
        let forgetting = self.beside(left.iter().map(Address::operation), async |claim| Ok(claim.update(|state| state.writers.retain(|instance, _| !left.contains(instance))).await?));
        forgetting.await
    }
}
