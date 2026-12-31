use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana::reference::Address;
use zirbana_accounts::ObjectReference;
use zirbana_maintenance::Maintenance;
use zirbana_provisioning::procedure::{Cause, Undo, Withdrawal};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::ServiceId;

use super::machines::MachineOrder;
use super::{Infrastructure, stored};
use crate::state::availability::Confirmation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPERATIONS_OF_MACHINES]

#[stored(derive_more::From)]
pub enum MachineOperation {
    Addition(MachineAddition),
    Loss(MachineLoss),
    Change(MachineChange),
}

#[stored(Copy)]
pub enum MachineAddition {
    Capacity,
    Build,
}

#[stored]
pub struct MachineLoss {
    pub since: Timestamp,
    pub confirmation: Confirmation,
    pub abandons: Option<BTreeSet<Address>> = None,
    pub resumes: Option<MachineChange> = None,
}

#[stored(Copy)]
pub enum MachineChange {
    Drain { off: bool },
    Replacement,
    Resize,
    Retirement,
    Update,
}

impl MachineOperation {
    pub(crate) const fn first(&self, drained: bool) -> MachineStage {
        match self {
            Self::Addition(_) => MachineStage::Installing,
            Self::Loss(_) => MachineStage::Fencing,
            Self::Change(MachineChange::Replacement) => MachineStage::Ordering { drained },
            Self::Change(MachineChange::Drain { .. } | MachineChange::Resize | MachineChange::Retirement | MachineChange::Update) => MachineStage::Draining,
        }
    }

    pub(crate) const fn is_disturbing(&self) -> bool {
        match self {
            Self::Loss(_) | Self::Change(MachineChange::Replacement | MachineChange::Resize | MachineChange::Update) => true,
            Self::Addition(_) | Self::Change(MachineChange::Drain { .. } | MachineChange::Retirement) => false,
        }
    }

    pub(crate) fn undo<E: Error>(&self, stage: MachineStage, cause: Cause<'_, E>) -> Undo<MachineStage> {
        let returning = || MachineStage::returning(BTreeSet::new());
        match (self, stage.properties().compensation, cause) {
            (Self::Loss(_), ..) | (_, Compensation::Dismissal { after_failure: false, .. }, Cause::Failed(_)) => Undo::Irreversible,
            (_, Compensation::Removal, Cause::Withdrawn(Withdrawal::Requested(reason))) => Undo::Stage(MachineStage::Removing { reason: Some(reason.clone()) }),
            (_, Compensation::Return, Cause::Withdrawn(Withdrawal::Requested(_))) => Undo::Stage(returning()),
            (_, Compensation::Completion, Cause::Withdrawn(Withdrawal::Requested(_))) => Undo::Stage(match stage {
                MachineStage::Dismissing { successor, reason, next } => MachineStage::Dismissing { successor, reason, next: next.map(|_| Box::new(returning())) },
                stage => stage,
            }),
            (_, Compensation::Dismissal { drained, .. }, cause) => {
                let next = match cause {
                    Cause::Failed(_) => Some(MachineStage::Drained),
                    Cause::Withdrawn(Withdrawal::Requested(_)) => Some(returning()),
                    Cause::Withdrawn(Withdrawal::Superseded) => None,
                };
                let successor = stage.properties().successor.cloned().map(Box::new);
                Undo::Stage(MachineStage::Dismissing { successor, reason: cause.to_string(), next: next.filter(|_| drained).map(Box::new) })
            }
            (_, _, Cause::Withdrawn(Withdrawal::Superseded)) if stage.properties().gives_way => Undo::Nothing,
            (_, Compensation::Removal | Compensation::Return | Compensation::Completion | Compensation::Impossible, _) => Undo::Irreversible,
        }
    }
}

// --- [STAGES]

#[stored]
pub struct Successor {
    pub order: MachineOrder,
    pub object: ObjectReference,
}

#[stored(stage)]
pub enum MachineStage {
    Installing,
    Fencing,
    Starting { since: Timestamp },
    Reserving { abandoned: BTreeSet<Address> },
    Ordering { drained: bool },
    Connecting { successor: Box<Successor>, drained: bool },
    Moving { successor: Box<Successor> },
    Dismissing { successor: Option<Box<Successor>>, reason: String, next: Option<Box<Self>> },
    Draining,
    Stopping { since: Option<Timestamp> },
    Drained,
    Updating { maintenance: Box<Maintenance>, running: BTreeSet<ServiceId> },
    Resizing,
    Replacing { former: ObjectReference, successor: Option<Box<Successor>> },
    Removing { reason: Option<String> },
    Returning { since: Timestamp, running: BTreeSet<ServiceId> },
    Serving { checked: Timestamp, down: BTreeMap<Address, String>, running: BTreeSet<ServiceId> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compensation {
    Removal,
    Dismissal { drained: bool, after_failure: bool },
    Return,
    Completion,
    Impossible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Downtime {
    Unplanned,
    Limited,
    Indefinite,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StageProperties<'stage> {
    pub claims_workloads: bool = false,
    pub gives_way: bool = false,
    pub compensation: Compensation = Compensation::Impossible,
    pub downtime: Downtime = Downtime::Unplanned,
    pub successor: Option<&'stage Successor> = None,
}

impl MachineStage {
    pub(crate) fn returning(running: BTreeSet<ServiceId>) -> Self { Self::Returning { since: Timestamp::now(), running } }

    pub(crate) fn properties(&self) -> StageProperties<'_> {
        match self {
            Self::Installing => StageProperties { claims_workloads: true, compensation: Compensation::Removal, .. },
            Self::Fencing | Self::Starting { .. } => StageProperties { .. },
            Self::Reserving { .. } => StageProperties { claims_workloads: true, .. },
            &Self::Ordering { drained } => StageProperties { compensation: Compensation::Dismissal { drained, after_failure: true }, .. },
            Self::Connecting { successor, drained } => StageProperties { compensation: Compensation::Dismissal { drained: *drained, after_failure: true }, successor: Some(successor), .. },
            Self::Moving { successor } => StageProperties { compensation: Compensation::Dismissal { drained: true, after_failure: false }, successor: Some(successor), .. },
            Self::Dismissing { successor, .. } => StageProperties { compensation: Compensation::Completion, successor: successor.as_deref(), .. },
            Self::Draining => StageProperties { gives_way: true, compensation: Compensation::Return, .. },
            Self::Stopping { .. } => StageProperties { gives_way: true, compensation: Compensation::Return, downtime: Downtime::Limited, .. },
            Self::Drained => StageProperties { gives_way: true, compensation: Compensation::Return, downtime: Downtime::Indefinite, .. },
            Self::Updating { .. } | Self::Resizing => StageProperties { claims_workloads: true, gives_way: true, downtime: Downtime::Limited, .. },
            Self::Replacing { successor, .. } => StageProperties { claims_workloads: true, successor: successor.as_deref(), .. },
            Self::Removing { .. } => StageProperties { claims_workloads: true, downtime: Downtime::Indefinite, .. },
            Self::Returning { .. } | Self::Serving { .. } => StageProperties { claims_workloads: true, gives_way: true, compensation: Compensation::Completion, .. },
        }
    }
}

// --- [OPEN_OPERATIONS]

#[derive(Debug, Clone, Copy)]
pub(crate) struct OpenOperation<'state> {
    pub request: &'state Request<Infrastructure>,
    pub operation: &'state MachineOperation,
    pub stage: Option<&'state MachineStage>,
}

impl<'state> OpenOperation<'state> {
    pub(crate) fn of(record: &'state Record<Infrastructure>) -> Option<Self> {
        let request = record.open()?;
        Some(Self { request, operation: request.work_of()?, stage: request.receipt_of::<MachineOperation>() })
    }

    pub(crate) fn resumable(&self) -> Option<MachineChange> {
        let is_undone = || self.stage.is_none_or(|stage| matches!(stage.properties().compensation, Compensation::Return | Compensation::Dismissal { .. }));
        match self.operation {
            &MachineOperation::Change(change @ (MachineChange::Drain { .. } | MachineChange::Replacement | MachineChange::Retirement)) => is_undone().then_some(change),
            MachineOperation::Addition(_) | MachineOperation::Loss(_) | MachineOperation::Change(MachineChange::Resize | MachineChange::Update) => None,
        }
    }

    pub(crate) fn joined(&self, requested: &MachineOperation) -> Option<(MachineOperation, Option<MachineStage>)> {
        let (former, stage) = (self.operation, self.stage.cloned());
        match (former, requested, stage) {
            (MachineOperation::Loss(former), MachineOperation::Loss(loss), stage) => {
                let loss = MachineLoss { abandons: loss.abandons.clone().or_else(|| former.abandons.clone()), resumes: former.resumes, ..loss.clone() };
                let next = match (stage, &loss.abandons) {
                    (Some(MachineStage::Returning { .. } | MachineStage::Serving { .. }), _) => Some(MachineStage::Fencing),
                    (Some(MachineStage::Starting { .. } | MachineStage::Reserving { .. }), Some(abandoned)) => Some(MachineStage::Reserving { abandoned: abandoned.clone() }),
                    (stage, _) => stage,
                };
                Some((loss.into(), next))
            }
            (MachineOperation::Addition(_), MachineOperation::Addition(_), stage) => Some((former.clone(), stage)),
            (_, _, Some(MachineStage::Returning { .. } | MachineStage::Serving { .. })) => None,
            (MachineOperation::Change(MachineChange::Replacement), MachineOperation::Change(MachineChange::Replacement), Some(MachineStage::Drained)) =>
                Some((former.clone(), Some(MachineStage::Ordering { drained: true }))),
            (former, requested, stage) => (former == requested).then(|| (former.clone(), stage)),
        }
    }
}
