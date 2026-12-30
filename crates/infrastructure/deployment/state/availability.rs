use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_provisioning::record::Record;
use zirbana_state::Holder;

use super::Snapshot;
use super::work::continuity::Data;
use super::work::lifecycle::{AdditionStage, ChangeStage, LossStage, MachineChange, MachineLoss, Return, Successor};
use super::work::machines::MachineOrder;
use super::work::{Receipt, Rewrite, Work};
use crate::definition::disclosure::Withheld;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Availability {
    #[display("absent")]
    Absent,
    #[display("ordered since {since} and not in service yet")]
    Ordered {
        #[schemars(with = "String")]
        since: Timestamp,
    },
    #[display("active")]
    Active,
    #[display("cordoned for its {cause} since {since}")]
    Cordoned {
        cause: Cause,
        #[schemars(with = "String")]
        since: Timestamp,
    },
    #[display("switched off since {since}")]
    Off {
        #[schemars(with = "String")]
        since: Timestamp,
    },
    #[display("lost since {since}, {confirmation}")]
    Lost {
        #[schemars(with = "String")]
        since: Timestamp,
        confirmation: Confirmation,
    },
}

impl Availability {
    #[must_use]
    pub const fn accepts_work(&self) -> bool { matches!(self, Self::Active) }

    #[must_use]
    pub const fn retains_work(&self) -> bool { matches!(self, Self::Active | Self::Cordoned { .. }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Cause {
    Drain,
    Replacement,
    Resize,
    Retirement,
    Return,
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, Rewrite)]
#[serde(tag = "by", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Confirmation {
    #[display("confirmed by its supplier ({reason})")]
    Supplier { reason: String },
    #[display("confirmed by {observers} of {of} controllers")]
    Observers { observers: NonZero<usize>, of: NonZero<usize> },
    #[display("confirmed {holder}{}", if *is_off { " as switched off" } else { "" })]
    Operator { holder: Holder, is_off: bool },
}

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Vacancy {
    Ready,
    Waiting { reason: String },
}

impl FromIterator<Self> for Vacancy {
    fn from_iter<T: IntoIterator<Item = Self>>(parts: T) -> Self {
        let reasons = parts.into_iter().filter_map(|part| match part {
            Self::Ready => None,
            Self::Waiting { reason } => Some(reason),
        });
        let reason = reasons.unique().join(", ");
        if reason.is_empty() { Self::Ready } else { Self::Waiting { reason } }
    }
}

// --- [CONDITIONS]

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Condition {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fences: BTreeMap<Address, Fenced>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[serde_as(as = "Vec<(_, _)>")]
    #[schemars(with = "Vec<(Data, AwaitedArchive)>")]
    pub awaiting: BTreeMap<Data, AwaitedArchive>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<HostUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub idle_since: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[display("{outcome} at {at}")]
pub struct HostUpdate {
    pub host_key: String,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub outcome: UpdateOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, Rewrite)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum UpdateOutcome {
    #[display("updated")]
    Completed,
    #[display("updated and restarted")]
    Restarted,
    #[display("updated, with a restart due in the next window")]
    RestartDue,
    #[display("deferred, as {reason}")]
    Deferred { reason: String },
    #[display("not updated, as {reason}")]
    Stopped { reason: String, repeats: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AwaitedArchive {
    pub reservation: Uuid,
    #[schemars(with = "Store")]
    pub store: Withheld<Store>,
    pub source: AwaitedSource,
    pub owners: BTreeSet<Address>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum AwaitedSource {
    Archive(zirbana_backup::Archive),
    Continuous {
        recovery: Recovery,
        #[schemars(with = "String")]
        until: Timestamp,
    },
}

impl AwaitedSource {
    pub(crate) const fn archive(&self) -> Option<&zirbana_backup::Archive> { if let Self::Archive(archive) = self { Some(archive) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Fenced {
    pub evidence: Evidence,
    #[schemars(with = "String")]
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, Rewrite)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Evidence {
    #[display("its writers ended on the running host and stay ended")]
    Halted,
    #[display("its supplier reports server {server} as off")]
    Off { server: String },
    #[display("its supplier reports server {server} as suspended")]
    Suspended { server: String },
    #[display("its supplier no longer has server {server}")]
    Gone { server: String },
    #[display("attested {holder}")]
    Attested { holder: Holder },
    #[display("the server of {filesystem} lets it write nothing there")]
    Excluded { filesystem: Id<{ Kind::SharedFilesystem }> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<MachineChange> for Cause {
    fn from(change: MachineChange) -> Self {
        match change {
            MachineChange::Drain { .. } => Self::Drain,
            MachineChange::Replacement => Self::Replacement,
            MachineChange::Resize => Self::Resize,
            MachineChange::Retirement => Self::Retirement,
            MachineChange::Update => Self::Update,
        }
    }
}

pub(crate) fn guards_itself(writer: &Address) -> bool { matches!(writer.segments(), [Segment::Instance(_) | Segment::Cluster(_), Segment::Machine(_), ..]) }

impl Snapshot {
    #[must_use]
    pub fn availability(&self, machine: &Machine) -> Availability {
        let has_server = || self.outputs::<MachineOrder>(&Address::from(&machine.id)).is_some();
        self.in_transition(machine.id.name()).unwrap_or_else(|| match (self.work(&Address::from(&machine.id).operation()), self.resumed(&machine.id)) {
            (Some(Work::MachineLoss(MachineLoss { since, .. })), Some(change)) => Availability::Cordoned { cause: change.into(), since: *since },
            (Some(Work::MachineChange(MachineChange::Retirement)), _) if !has_server() => Availability::Absent,
            (None, _) if !machine.is_permanent() && !has_server() => Availability::Absent,
            (Some(_) | None, _) => Availability::Active,
        })
    }

    pub(crate) fn resumed(&self, machine: &Id<{ Kind::Machine }>) -> Option<MachineChange> {
        let record = self.record(&Address::from(machine).operation()).filter(|record| record.open().is_none())?;
        self.resumption(machine, &record.current.as_ref()?.work)
    }

    pub(crate) fn replaced(&self) -> impl Iterator<Item = Address> {
        let is_replaced = |receipt: &Receipt| matches!(receipt, Receipt::MachineChange(stage) if stage.successor().is_some() || matches!(stage, ChangeStage::Ordering { .. }));
        self.operations.iter().filter(move |(_, record)| record.open().and_then(|request| request.receipt.as_ref()).is_some_and(is_replaced)).map(|(machine, _)| machine.clone())
    }

    pub(crate) fn successors(&self) -> impl Iterator<Item = &Successor> {
        self.operations.values().filter_map(|record| if let Receipt::MachineChange(stage) = record.open()?.receipt.as_ref()? { stage.successor() } else { None })
    }

    pub(crate) fn takes_work_again(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let request = self.record(&Address::from(machine).operation()).and_then(Record::open);
        let receipt = request.filter(|request| self.resumption(machine, &request.work).is_none()).and_then(|request| request.receipt.as_ref());
        matches!(
            receipt,
            Some(
                Receipt::MachineAddition(AdditionStage::Placing)
                    | Receipt::MachineLoss(LossStage::Returning { .. } | LossStage::Returned { .. })
                    | Receipt::MachineChange(ChangeStage::Returning(_) | ChangeStage::Returned { .. })
            )
        )
    }

    pub(crate) fn is_given_back(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let open = self.record(&Address::from(machine).operation()).and_then(Record::open);
        open.is_some_and(|request| match (&request.work, request.receipt.as_ref()) {
            (_, Some(Receipt::MachineAddition(AdditionStage::Removing { .. }) | Receipt::MachineChange(ChangeStage::Retiring))) => true,
            (Work::MachineAddition(_), _) => request.withdrawal.is_some(),
            _ => false,
        })
    }

    fn resumption(&self, machine: &Id<{ Kind::Machine }>, work: &Work) -> Option<MachineChange> {
        let Work::MachineLoss(MachineLoss { since, resumes: Some(change), .. }) = work else { return None };
        let is_replaced = self.record(&Address::from(machine)).and_then(|record| record.current.as_ref()).is_some_and(|request| request.at > *since);
        Some(*change).filter(|change| !(is_replaced && *change == MachineChange::Replacement))
    }

    pub(crate) fn retains_work(&self, machine: &Name) -> bool { self.in_transition(machine).is_none_or(|availability| availability.retains_work()) }

    pub(crate) fn is_open_to_visitors(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        self.in_transition(machine.name()).map_or_else(|| self.resumed(machine).is_none(), |_| self.takes_work_again(machine))
    }

    pub(crate) fn is_lost(&self, machine: &Name) -> bool { matches!(self.in_transition(machine), Some(Availability::Lost { .. })) }

    pub(crate) fn is_down(&self, machine: &Name) -> bool { matches!(self.in_transition(machine), Some(Availability::Lost { .. } | Availability::Off { .. })) }

    pub(crate) fn was_down(&self, machine: &Name, at: Timestamp) -> bool {
        let operation = self.record(&Address::from(Segment::Machine(machine.clone())).operation()).and_then(Record::last);
        operation.is_some_and(|request| {
            matches!(request.work, Work::MachineLoss(_) | Work::MachineChange(MachineChange::Drain { off: true }))
                && request.at <= at
                && request.outcome.as_ref().is_none_or(|outcome| at <= outcome.at)
        })
    }

    pub(crate) fn is_departing(&self, machine: &Name) -> bool {
        let address = Address::from(Segment::Machine(machine.clone()));
        let is_recorded = |former: &ObjectReference| self.outputs::<MachineOrder>(&address).is_some_and(|order| order.object == *former);
        match self.record(&address.operation()).and_then(Record::open).and_then(|request| request.receipt.as_ref()) {
            Some(Receipt::MachineChange(ChangeStage::Retiring) | Receipt::MachineAddition(AdditionStage::Removing { .. })) => true,
            Some(Receipt::MachineChange(ChangeStage::Replacing { former, .. }) | Receipt::MachineLoss(LossStage::Replacing { former })) => is_recorded(former),
            Some(_) | None => false,
        }
    }

    pub(crate) fn is_off(&self, machine: &Name) -> bool {
        let Some(Availability::Lost { since, confirmation }) = self.in_transition(machine) else { return false };
        let is_proof = |fenced: &Fenced| fenced.at >= since && matches!(fenced.evidence, Evidence::Off { .. } | Evidence::Suspended { .. } | Evidence::Gone { .. } | Evidence::Attested { .. });
        let is_ordered = self.work(&Segment::Machine(machine.clone()).into()).is_some_and(|work| matches!(work, Work::Machine(_)));
        !is_ordered && matches!(confirmation, Confirmation::Operator { is_off: true, .. })
            || self.condition(machine).and_then(|condition| condition.fences.get(&Address::from(Segment::Machine(machine.clone())))).is_some_and(is_proof)
    }

    pub(crate) fn in_transition(&self, machine: &Name) -> Option<Availability> {
        let request = self.record(&Address::from(Segment::Machine(machine.clone())).operation())?.open()?;
        match (request.at, &request.work, request.receipt.as_ref()) {
            (
                _,
                Work::MachineChange(MachineChange::Replacement),
                None | Some(Receipt::MachineChange(ChangeStage::Ordering { drained: false } | ChangeStage::Starting { drained: false, .. } | ChangeStage::Dismissing { next: None, .. })),
            ) => None,
            (_, _, Some(Receipt::MachineAddition(AdditionStage::Placing) | Receipt::MachineLoss(LossStage::Returned { .. }) | Receipt::MachineChange(ChangeStage::Returned { .. }))) =>
                Some(Availability::Active),
            (_, _, Some(Receipt::MachineLoss(LossStage::Returning { since }) | Receipt::MachineChange(ChangeStage::Returning(Return { since, .. })))) =>
                Some(Availability::Cordoned { cause: Cause::Return, since: *since }),
            (since, _, Some(Receipt::MachineAddition(AdditionStage::Removing { .. }))) => Some(Availability::Cordoned { cause: Cause::Retirement, since }),
            (since, Work::MachineAddition(_), _) | (since, _, Some(Receipt::MachineLoss(LossStage::Replacing { .. }) | Receipt::MachineChange(ChangeStage::Replacing { .. }))) =>
                Some(Availability::Ordered { since }),
            (_, Work::MachineLoss(MachineLoss { since, confirmation, .. }), _) => Some(Availability::Lost { since: *since, confirmation: confirmation.clone() }),
            (since, Work::MachineChange(MachineChange::Drain { off: true }), Some(Receipt::MachineChange(ChangeStage::Drained))) => Some(Availability::Off { since }),
            (since, &Work::MachineChange(change), _) => Some(Availability::Cordoned { cause: change.into(), since }),
            _ => None,
        }
    }
}
