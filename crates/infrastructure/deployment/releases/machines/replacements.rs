use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind, Origin};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Request;

use super::operation;
use crate::DeploymentError;
use crate::machines::servers::is_ordered;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Confirmation};
use crate::state::work::lifecycle::{MachineChange, MachineLoss, MachineOperation, MachineStage, Successor};
use crate::state::work::{Infrastructure, Supplied};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const UNORDERED: &str = "its definition orders no server";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(super) fn require_replaceable(state: &Snapshot, machine: &Machine, operation: &MachineOperation) -> Result<(), DeploymentError> {
    let local = state.volumes.owners_on(machine.id.name());
    is_ordered(machine).ok_or_else(|| DeploymentError::refused(&machine.id, UNORDERED))?;
    let is_lost = matches!(operation, MachineOperation::Loss(_)) && !matches!(state.target(machine).availability, Availability::Off { .. });
    (is_lost || local.is_empty()).ok_or_else(|| DeploymentError::refused(&machine.id, format_args!("is not lost and holds {}. Move that to another machine first", local.iter().format(", "))))
}

impl Operator<'_> {
    pub(crate) async fn replacement(&self, state: &Snapshot, machine: &Machine, abandoned: &BTreeSet<Address>) -> Result<Option<MachineOperation>, DeploymentError> {
        let planned = || MachineOperation::from(MachineChange::Replacement { drained: false });
        let requested = match state.machine_operation(machine.id.name()).map(|open| (open.operation, open.stage)) {
            None | Some((MachineOperation::Change(MachineChange::Drain { .. }), _)) => {
                let lost = |reason| MachineLoss { since: Timestamp::now(), confirmation: Confirmation::Supplier { reason }, abandons: Some(abandoned.clone()), .. }.into();
                self.confirmed_loss(state, machine).await?.map_or_else(planned, lost)
            }
            Some((MachineOperation::Loss(loss), MachineStage::Fencing | MachineStage::Starting { .. } | MachineStage::Reserving)) =>
                MachineLoss { abandons: Some(abandoned.clone()), ..loss.clone() }.into(),
            Some((MachineOperation::Change(MachineChange::Replacement { .. }), MachineStage::Drained)) => planned(),
            Some((MachineOperation::Change(MachineChange::Replacement { .. }), _) | (_, MachineStage::Replacing { .. })) => return Ok(None),
            Some(_) => return Err(DeploymentError::refused(&machine.id, "is in the middle of another change. `zirbana machine status` shows it")),
        };
        require_replaceable(state, machine, &requested)?;
        Ok(Some(requested))
    }

    // --- [ORDERS]

    pub(super) async fn order_server(&self, machine: &Machine, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Box<Successor>, DeploymentError> {
        let object = Box::pin(self.supply_server(machine, step, state)).await?;
        Ok(Box::new(Successor { order: machine.into(), object }))
    }

    pub(crate) async fn settle_successor(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let machine = self.environment.machines.iter().find(|machine| operation(machine) == *address).ok_or_else(|| DeploymentError::refused(address, "has no recorded declaration"))?;
        let successor = self.order_server(machine, state, step).await?;
        let next = format!("holds server {}, and `zirbana machine replace {} {}` goes on with it", successor.object.identity.id, self.name(), machine.id);
        step.submit(MachineStage::Connecting(successor)).await?;
        Err(DeploymentError::refused(address, next))
    }
}

// --- [RECORDS]

impl Successor {
    pub(crate) fn take_place(&self, machine: &Id<{ Kind::Machine }>, state: &mut Snapshot) {
        let (address, supplied) = (Address::from(machine), Supplied { object: self.object.clone(), origin: Origin::Create, details: () });
        state.hosts.remove(machine.name());
        state.records.retain(|recorded, _| !address.contains(recorded));
        state.place(&address, Request { id: self.object.owner.unwrap_or_else(Uuid::new_v4), ..Request::completed(self.order.clone(), supplied) });
    }
}
