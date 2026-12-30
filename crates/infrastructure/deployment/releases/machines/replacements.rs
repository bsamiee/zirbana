use std::collections::BTreeSet;
use std::error::Report;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana_accounts::ObjectReference;
use zirbana_compute::machines;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo, Withdrawal};
use zirbana_provisioning::record::{Outcome, Record, Request};

use super::recovery::require_replaceable;
use super::{Lifecycle, awaiting, operation, server, waiting};
use crate::DeploymentError;
use crate::continuity::refused;
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::state::availability::Vacancy;
use crate::state::work::lifecycle::{ChangeStage, MachineChange, Return, Successor};
use crate::state::work::machines::MachineOrder;
use crate::state::work::{Infrastructure, Receipt, Resource, Supplied, Work};
use crate::state::{Identities, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Lifecycle<'_> {
    pub(super) fn is_drained(&self, state: &Snapshot) -> bool {
        let former = state.record(&operation(self.machine)).and_then(|record| record.latest.as_ref()).map(|request| (&request.work, &request.receipt));
        let was_draining = matches!(former, Some((Work::MachineChange(MachineChange::Drain { .. }), Some(Receipt::MachineChange(ChangeStage::Draining | ChangeStage::Drained)))));
        was_draining || state.resumed(&self.machine.id).is_some()
    }

    pub(super) async fn order_successor(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        state: &Snapshot,
        drained: bool,
    ) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        if !step.has_created::<machines::Machine>() {
            require_replaceable(state, self.machine, true)?;
            server(state, self.machine).ok_or_else(|| refused(self.name(), "has no recorded server"))?;
            if let Some(obstacle) = self.obstacle(state).await? {
                return Ok(awaiting(ChangeStage::Ordering { drained }, obstacle));
            }
        }
        let successor = order(&self.operator.connections(self.environment), self.machine, None, state, step).await?;
        Ok(Next::Stage(ChangeStage::Starting { successor, drained }))
    }

    pub(super) async fn start_successor(
        &self,
        step: &Step<'_, Infrastructure, DeploymentError>,
        state: &Snapshot,
        successor: Box<Successor>,
    ) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        let mut succeeded = state.clone();
        successor.take_place(&self.machine.id, &mut succeeded);
        let connections = self.operator.connections(self.environment);
        step.bounded(Box::pin(servers::first_login(&connections, self.machine, (&succeeded).into()))).await??;
        Ok(Next::Stage(ChangeStage::Moving { successor }))
    }

    pub(super) async fn move_to_successor(&self, state: &Snapshot, successor: Box<Successor>) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        let former = server(state, self.machine).cloned().ok_or_else(|| refused(self.name(), "has no recorded server"))?;
        let moving = ChangeStage::Moving { successor: successor.clone() };
        match self.vacate().await? {
            Vacancy::Waiting { reason } => Ok(waiting(moving, reason)),
            Vacancy::Ready if let Some(kept) = self.kept(state) => Ok(awaiting(moving, kept)),
            Vacancy::Ready => self.leave(moving, ChangeStage::Replacing { former, successor }).await,
        }
    }

    pub(super) async fn hand_over(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        state: &Snapshot,
        former: &ObjectReference,
        successor: Box<Successor>,
    ) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        if server(state, self.machine) == Some(former)
            && let Some(kept) = self.kept(state)
        {
            return Ok(awaiting(ChangeStage::Moving { successor }, kept));
        }
        self.retire(step, former, Some(&successor)).await?;
        self.order().await?;
        Ok(Next::Stage(returning()))
    }

    pub(super) async fn dismiss_successor(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        successor: Option<&Successor>,
        (reason, next): (String, Option<Box<ChangeStage>>),
    ) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        let connections = self.operator.connections(self.environment);
        let capacity = successor.map_or(&self.machine.capacity, |successor| &successor.order.capacity);
        Box::pin(servers::dismiss(connections.accounts(self.machine).await?, capacity, successor.map(|successor| &successor.object), step)).await?;
        Ok(next.map_or_else(|| Next::Undone { reason }, |next| Next::Stage(*next)))
    }
}

pub(super) fn undo(stage: ChangeStage, cause: Cause<'_, DeploymentError>) -> Undo<ChangeStage> {
    let (successor, is_drained) = match (stage, cause) {
        (ChangeStage::Ordering { drained }, _) => (None, drained),
        (ChangeStage::Starting { successor, drained }, _) => (Some(successor), drained),
        (ChangeStage::Moving { successor }, Cause::Withdrawn(_)) => (Some(successor), true),
        _ => return Undo::Irreversible,
    };
    let (reason, next) = match cause {
        Cause::Failed(failure) => (Report::new(failure).to_string(), Some(ChangeStage::Drained)),
        Cause::Withdrawn(withdrawal @ Withdrawal::Requested(_)) => (withdrawal.to_string(), Some(returning())),
        Cause::Withdrawn(withdrawal @ Withdrawal::Superseded) => (withdrawal.to_string(), None),
    };
    Undo::Stage(ChangeStage::Dismissing { successor, reason, next: next.filter(|_| is_drained).map(Box::new) })
}

fn returning() -> ChangeStage { ChangeStage::Returning(Return { since: Timestamp::now(), running: BTreeSet::new() }) }

// --- [ORDERS]

async fn order(
    connections: &Connections<'_>,
    machine: &Machine,
    object: Option<&str>,
    state: &Snapshot,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Box<Successor>, DeploymentError> {
    let attachment = connections.operator.topology(connections.environment, None).attachment(&machine.id, Identities::of(state, step))?;
    let object = Box::pin(servers::reserve(connections, machine, (object, attachment.as_ref()), step, state)).await?;
    Ok(Box::new(Successor { order: machine.into(), object }))
}

pub(crate) async fn settle(
    connections: &Connections<'_>,
    state: &Snapshot,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
    object: Option<&str>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address;
    let machine = connections.environment.machines.iter().find(|machine| operation(machine) == *address).ok_or_else(|| refused(address, "has no recorded declaration"))?;
    let drained = matches!(step.receipt(), Some(Receipt::MachineChange(ChangeStage::Ordering { drained: true })));
    let successor = order(connections, machine, object, state, step).await?;
    let next = format!("holds server {}, and `zirbana machine replace {} {}` goes on with it", successor.object.identity.id, connections.environment.id.name(), machine.id);
    step.submit(ChangeStage::Starting { successor, drained }).await?;
    Err(refused(&step.change.address, next))
}

// --- [RECORDS]

impl Successor {
    pub(crate) fn take_place(&self, machine: &Id<{ Kind::Machine }>, state: &mut Snapshot) {
        let (address, now) = (Address::from(machine), Timestamp::now());
        let outputs = MachineOrder::complete(Supplied::new(None, self.object.clone(), &Origin::Create, ()), ());
        let current = Request {
            id: self.object.owner.unwrap_or_else(Uuid::new_v4),
            at: now,
            action: Action::Create,
            work: self.order.clone().into(),
            basis: None,
            outcome: Some(Outcome { at: now, result: Ok(outputs) }),
            ..
        };
        state.hosts.remove(machine.name());
        state.records.retain(|recorded, _| !address.contains(recorded));
        state.records.insert(address, Record { current: Some(current), .. });
    }
}
