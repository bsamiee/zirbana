use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana::reference::Address;
use zirbana_accounts::ObjectReference;
use zirbana_maintenance::Maintenance;
use zirbana_provisioning::procedure::{Cause, Stage, Undo, Withdrawal};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::ServiceId;

use super::machines::MachineOrder;
use super::{Infrastructure, stored};
use crate::DeploymentError;
use crate::state::availability::Confirmation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[stored(derive_more::From, strum::EnumTryAs)]
pub enum MachineOperation {
    Addition(MachineAddition),
    Loss(MachineLoss),
    Change(MachineChange),
}

impl MachineOperation {
    pub(crate) const fn first(&self) -> &'static MachineStage {
        match self {
            Self::Addition(_) => &MachineStage::Installing,
            Self::Loss(_) => &MachineStage::Fencing,
            Self::Change(MachineChange::Replacement { .. }) => &MachineStage::Ordering,
            Self::Change(MachineChange::Drain { .. } | MachineChange::Resize | MachineChange::Retirement | MachineChange::Update) => &MachineStage::Draining,
        }
    }

    pub(crate) const fn is_disturbing(&self) -> bool {
        match self {
            Self::Loss(_) | Self::Change(MachineChange::Replacement { .. } | MachineChange::Resize | MachineChange::Update) => true,
            Self::Addition(_) | Self::Change(MachineChange::Drain { .. } | MachineChange::Retirement) => false,
        }
    }

    pub(crate) fn resuming(self, interrupted: Option<MachineChange>) -> Self {
        match self {
            Self::Loss(loss) => MachineLoss { resumes: loss.resumes.or(interrupted), ..loss }.into(),
            Self::Change(MachineChange::Replacement { drained }) => MachineChange::Replacement { drained: drained || interrupted.is_some() }.into(),
            Self::Addition(_) | Self::Change(MachineChange::Drain { .. } | MachineChange::Resize | MachineChange::Retirement | MachineChange::Update) => self,
        }
    }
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

#[stored(Copy, strum::EnumDiscriminants)]
#[strum_discriminants(name(ChangeKind), derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema, strum::Display), serde(rename_all = "camelCase"), strum(serialize_all = "lowercase"))]
pub enum MachineChange {
    Drain { off: bool },
    Replacement { drained: bool },
    Resize,
    Retirement,
    Update,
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
    Starting { since: Option<Timestamp> },
    Reserving,
    Ordering,
    Connecting(Box<Successor>),
    Moving(Box<Successor>),
    Dismissing { successor: Option<Box<Successor>>, reason: String, next: Option<Box<Self>> },
    Draining,
    Stopping { since: Option<Timestamp> },
    Drained,
    Updating { maintenance: Box<Maintenance>, running: BTreeSet<ServiceId> },
    Resizing,
    Replacing { former: ObjectReference, successor: Option<Box<Successor>> },
    Removing { reason: Option<String> },
    Returning { since: Timestamp, down: BTreeMap<Address, String>, running: BTreeSet<ServiceId> },
    Serving { since: Timestamp, checked: Timestamp, down: BTreeMap<Address, String>, running: BTreeSet<ServiceId> },
}

impl MachineStage {
    pub(crate) fn returning(running: BTreeSet<ServiceId>) -> Self { Self::Returning { since: Timestamp::now(), down: BTreeMap::new(), running } }

    pub(crate) const fn is_back(&self) -> bool { matches!(self, Self::Returning { .. } | Self::Serving { .. }) }

    pub(crate) const fn claims_workloads(&self) -> bool {
        self.is_back() || matches!(self, Self::Installing | Self::Reserving | Self::Updating { .. } | Self::Resizing | Self::Replacing { .. } | Self::Removing { .. })
    }

    pub(crate) const fn downtime(&self) -> Downtime {
        match self {
            Self::Stopping { .. } | Self::Updating { .. } | Self::Resizing => Downtime::Limited,
            Self::Drained | Self::Removing { .. } => Downtime::Indefinite,
            _ => Downtime::Unplanned,
        }
    }

    pub(crate) fn successor(&self) -> Option<&Successor> {
        match self {
            Self::Connecting(successor) | Self::Moving(successor) => Some(successor),
            Self::Dismissing { successor, .. } | Self::Replacing { successor, .. } => successor.as_deref(),
            _ => None,
        }
    }

    pub(crate) const fn is_reversible(&self) -> bool { matches!(self, Self::Ordering | Self::Connecting(_) | Self::Moving(_) | Self::Draining | Self::Stopping { .. } | Self::Drained) }
}

impl Stage<Infrastructure> for MachineStage {
    fn undo(self, request: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        let operation = request.work_of::<MachineOperation>();
        let onward = match cause {
            Cause::Failed(_) => Some(Self::Drained),
            Cause::Withdrawn(Withdrawal::Requested(_)) => Some(Self::returning(BTreeSet::new())),
            Cause::Withdrawn(Withdrawal::Superseded) => None,
        };
        let drained = matches!(operation, Some(MachineOperation::Change(MachineChange::Replacement { drained: true })));
        let dismissing = |successor, drained| Undo::Stage(Self::Dismissing { successor, reason: cause.to_string(), next: onward.clone().filter(|_| drained).map(Box::new) });
        match (self, cause) {
            (Self::Serving { .. }, Cause::Withdrawn(Withdrawal::Superseded)) => Undo::Nothing,
            _ if matches!(operation, Some(MachineOperation::Loss(_))) => Undo::Irreversible,
            (Self::Ordering, _) => dismissing(None, drained),
            (Self::Connecting(successor), _) => dismissing(Some(successor), drained),
            (Self::Moving(successor), Cause::Withdrawn(_)) => dismissing(Some(successor), true),
            (Self::Installing, Cause::Withdrawn(Withdrawal::Requested(reason))) => Undo::Stage(Self::Removing { reason: Some(reason.clone()) }),
            (Self::Dismissing { successor, reason, next }, Cause::Withdrawn(Withdrawal::Requested(_))) => Undo::Stage(Self::Dismissing { successor, reason, next: next.and(onward.map(Box::new)) }),
            (Self::Draining | Self::Stopping { .. } | Self::Drained, Cause::Withdrawn(_)) => onward.map_or(Undo::Nothing, Undo::Stage),
            (stage @ (Self::Returning { .. } | Self::Serving { .. }), Cause::Withdrawn(_)) => onward.map_or(Undo::Nothing, |_| Undo::Stage(stage)),
            (Self::Updating { .. } | Self::Resizing, Cause::Withdrawn(Withdrawal::Superseded)) => Undo::Nothing,
            _ => Undo::Irreversible,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Downtime {
    Unplanned,
    Limited,
    Indefinite,
}

// --- [RECORDS]

#[derive(Debug, Clone, Copy)]
pub(crate) struct OpenOperation<'state> {
    pub request: &'state Request<Infrastructure>,
    pub operation: &'state MachineOperation,
    pub stage: &'state MachineStage,
}

impl<'state> OpenOperation<'state> {
    pub(crate) fn of(record: &'state Record<Infrastructure>) -> Option<Self> {
        let request = record.open()?;
        let operation = request.work_of::<MachineOperation>()?;
        Some(Self { request, operation, stage: request.receipt_of::<MachineOperation>().unwrap_or_else(|| operation.first()) })
    }

    pub(crate) const fn is_given_back(&self) -> bool { matches!(self.stage, MachineStage::Removing { .. }) || matches!(self.stage, MachineStage::Installing) && self.request.withdrawal().is_some() }

    pub(crate) fn gives_way(&self) -> bool {
        let undone = self.stage.clone().undo(self.request, Cause::Withdrawn(&Withdrawal::Superseded));
        !self.request.is_sent() || undone == Undo::Nothing && !self.request.has_open_order()
    }

    pub(crate) fn resumable(&self) -> Option<MachineChange> {
        match self.operation {
            &MachineOperation::Change(change @ (MachineChange::Drain { .. } | MachineChange::Replacement { .. } | MachineChange::Retirement)) => self.stage.is_reversible().then_some(change),
            MachineOperation::Addition(_) | MachineOperation::Loss(_) | MachineOperation::Change(MachineChange::Resize | MachineChange::Update) => None,
        }
    }

    pub(crate) fn joined(&self, requested: &MachineOperation) -> Option<(MachineOperation, Option<MachineStage>)> {
        match (self.operation, requested, self.stage) {
            (MachineOperation::Loss(former), MachineOperation::Loss(loss), stage) => {
                let loss = MachineLoss { abandons: loss.abandons.clone().or_else(|| former.abandons.clone()), resumes: former.resumes, ..loss.clone() };
                let next = match (stage, &loss.abandons) {
                    _ if stage.is_back() => Some(MachineStage::Fencing),
                    (MachineStage::Starting { .. }, Some(_)) => Some(MachineStage::Reserving),
                    _ => None,
                };
                Some((loss.into(), next))
            }
            (former @ MachineOperation::Addition(_), MachineOperation::Addition(_), _) => Some((former.clone(), None)),
            (MachineOperation::Change(MachineChange::Drain { .. } | MachineChange::Resize | MachineChange::Retirement), _, stage) if stage.is_back() => None,
            (former @ MachineOperation::Change(MachineChange::Replacement { .. }), MachineOperation::Change(MachineChange::Replacement { .. }), stage) =>
                Some((former.clone(), (*stage == MachineStage::Drained).then_some(MachineStage::Ordering))),
            (former, requested, _) => (former == requested).then(|| (former.clone(), None)),
        }
    }
}
