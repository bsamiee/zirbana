use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_compute::fencing::{self, Halted};
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Holder;

use super::Snapshot;
use super::work::continuity::Data;
use super::work::lifecycle::{MachineChange, MachineLoss, MachineOperation, MachineStage, OpenOperation, Successor};
use super::work::machines::MachineOrder;
use super::work::{Infrastructure, Rewrite, Work};
use crate::definition::disclosure::Withheld;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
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
    pub const fn accepts_work(&self) -> bool { matches!(self, Self::Active) }

    pub const fn retains_work(&self) -> bool { matches!(self, Self::Active | Self::Cordoned { .. }) }

    pub const fn returning_since(&self) -> Option<Timestamp> { if let Self::Cordoned { cause: Cause::Return, since } = self { Some(*since) } else { None } }

    pub const fn is_returning(&self) -> bool { self.returning_since().is_some() }

    pub const fn is_lost(&self) -> bool { matches!(self, Self::Lost { .. }) }

    pub const fn is_down(&self) -> bool { matches!(self, Self::Lost { .. } | Self::Off { .. }) }

    pub const fn is_out_of_service(&self) -> bool { self.is_down() || self.is_returning() || matches!(self, Self::Ordered { .. }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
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

#[derive(Debug, Clone, Copy, derive_more::From)]
pub enum Site<'on> {
    Machine(&'on Machine),
    Target(&'on ComputeTarget),
    Name(&'on Name),
}

impl<'on> Site<'on> {
    fn machine(self) -> Option<&'on Name> {
        match self {
            Self::Machine(machine) => Some(machine.id.name()),
            Self::Target(on) => on.try_as_machine_ref().map(Id::name),
            Self::Name(name) => Some(name),
        }
    }
}

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Target<'state> {
    #[deref]
    pub availability: Availability,
    record: Option<&'state Record<Infrastructure>>,
    resumes: Option<MachineChange>,
    pub(crate) is_proven_off: bool,
}

impl<'state> Target<'state> {
    fn open(&self) -> Option<OpenOperation<'state>> { OpenOperation::of(self.record?) }

    fn comes_back(&self) -> bool { self.open().is_some_and(|open| open.stage.is_back()) }

    pub(crate) const fn is_gone(&self) -> bool { self.is_proven_off || matches!(self.availability, Availability::Absent) }

    pub(crate) fn is_changing(&self) -> bool { self.open().is_some_and(|open| open.availability().is_some()) }

    pub(crate) fn is_given_back(&self) -> bool { self.open().is_some_and(|open| open.is_given_back()) }

    pub(crate) fn takes_work_again(&self) -> bool { self.resumes.is_none() && self.comes_back() }

    pub(crate) fn is_open_to_visitors(&self) -> bool { self.resumes.is_none() && (self.comes_back() || !self.is_changing()) }

    pub(crate) fn resumed(&self) -> Option<MachineChange> { self.resumes.filter(|_| self.open().is_none()) }

    pub(crate) fn has_missed(&self, at: Timestamp) -> bool {
        let was_away = |request: &Request<Infrastructure>| {
            matches!(request.work_of::<MachineOperation>(), Some(MachineOperation::Loss(_) | MachineOperation::Change(MachineChange::Drain { off: true })))
                && request.at <= at
                && request.ended().is_none_or(|ended| at <= ended)
        };
        self.is_down() || self.record.and_then(Record::last).is_some_and(was_away)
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
    #[display("its supplier reports server {server} as {reports}")]
    Supplier { server: String, reports: fencing::Evidence },
    #[display("attested {holder}")]
    Attested { holder: Holder },
    #[display("the server of {filesystem} lets it write nothing there")]
    Excluded { filesystem: Id<{ Kind::SharedFilesystem }> },
}

impl Evidence {
    pub(crate) const fn is_of_machine(&self) -> bool { matches!(self, Self::Supplier { .. } | Self::Attested { .. }) }
}

impl From<Halted> for Evidence {
    fn from(halted: Halted) -> Self { Self::Supplier { server: halted.place.machine, reports: halted.evidence } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<MachineChange> for Cause {
    fn from(change: MachineChange) -> Self {
        match change {
            MachineChange::Drain { .. } => Self::Drain,
            MachineChange::Replacement { .. } => Self::Replacement,
            MachineChange::Resize => Self::Resize,
            MachineChange::Retirement => Self::Retirement,
            MachineChange::Update => Self::Update,
        }
    }
}

pub(crate) fn guards_itself(writer: &Address) -> bool { matches!(writer.segments(), [Segment::Instance(_), Segment::Machine(_), ..]) }

impl OpenOperation<'_> {
    fn availability(&self) -> Option<Availability> {
        let since = self.request.at;
        match (self.operation, self.stage) {
            (MachineOperation::Change(MachineChange::Replacement { drained: false }), MachineStage::Ordering | MachineStage::Connecting(_) | MachineStage::Dismissing { next: None, .. }) => None,
            (_, MachineStage::Serving { .. }) => Some(Availability::Active),
            (_, &MachineStage::Returning { since, .. }) => Some(Availability::Cordoned { cause: Cause::Return, since }),
            (_, MachineStage::Removing { .. }) => Some(Availability::Cordoned { cause: Cause::Retirement, since }),
            (MachineOperation::Addition(_), _) | (_, MachineStage::Replacing { .. }) => Some(Availability::Ordered { since }),
            (MachineOperation::Loss(MachineLoss { since, confirmation, .. }), _) => Some(Availability::Lost { since: *since, confirmation: confirmation.clone() }),
            (MachineOperation::Change(MachineChange::Drain { off: true }), MachineStage::Drained) => Some(Availability::Off { since }),
            (&MachineOperation::Change(change), _) => Some(Availability::Cordoned { cause: change.into(), since }),
        }
    }
}

impl Snapshot {
    // --- [TARGETS]

    pub fn target<'on>(&self, on: impl Into<Site<'on>>) -> Target<'_> {
        let on = on.into();
        let Some(name) = on.machine() else { return Target { availability: Availability::Active, record: None, resumes: None, is_proven_off: false } };
        let machine = Address::from(Segment::Machine(name.clone()));
        let record = self.record(&machine.operation());
        let open = record.and_then(OpenOperation::of);
        let operation = open.map(|open| open.operation).or_else(|| record?.work_of::<MachineOperation>());

        let has_new_server = |since: Timestamp| self.current(&machine).is_some_and(|request| request.at > since);
        let loss = operation.and_then(MachineOperation::try_as_loss_ref);
        let resumed = loss.and_then(|loss| Some((loss.resumes?, loss.since))).filter(|(change, since)| !matches!(change, MachineChange::Replacement { .. }) || !has_new_server(*since));
        let is_unknown = matches!(on, Site::Target(_)) && open.is_none() && !self.hosts.contains_key(name);
        let is_unordered = matches!(on, Site::Machine(declared) if !declared.is_permanent()) && operation.is_none();
        let is_retired = matches!(operation, Some(MachineOperation::Change(MachineChange::Retirement)));
        let is_there = || !is_unknown && (!is_unordered && !is_retired || self.object(&machine).is_some());
        let cordoned = || resumed.map(|(change, since)| Availability::Cordoned { cause: change.into(), since });
        let availability = open.and_then(|open| open.availability()).or_else(cordoned).unwrap_or_else(|| if is_there() { Availability::Active } else { Availability::Absent });

        let is_proven_off = if let Availability::Lost { since, confirmation } = &availability {
            let fence = self.condition(name).fences.get(&machine);
            let is_attested = matches!(confirmation, Confirmation::Operator { is_off: true, .. }) && !matches!(self.work(&machine), Some(Work::Machine(_)));
            is_attested || fence.is_some_and(|fenced| fenced.at >= *since && fenced.evidence.is_of_machine())
        } else {
            false
        };
        Target { availability, record, resumes: resumed.map(|(change, _)| change), is_proven_off }
    }

    pub(crate) fn machine_operation(&self, machine: &Name) -> Option<OpenOperation<'_>> { OpenOperation::of(self.record(&Address::from(Segment::Machine(machine.clone())).operation())?) }

    // --- [SERVERS]

    pub(crate) fn server(&self, machine: &Id<{ Kind::Machine }>) -> Option<&ObjectReference> { self.object(&machine.into()) }

    pub(crate) fn capacity<'held>(&'held self, machine: &'held Machine) -> &'held Capacity { self.work_of::<MachineOrder>(&(&machine.id).into()).map_or(&machine.capacity, |order| &order.capacity) }

    pub(crate) fn is_departing(&self, machine: &Name) -> bool {
        match self.machine_operation(machine).map(|open| open.stage) {
            Some(MachineStage::Removing { .. }) => true,
            Some(MachineStage::Replacing { former, .. }) => self.object(&Segment::Machine(machine.clone()).into()) == Some(former),
            Some(_) | None => false,
        }
    }

    pub(crate) fn replaced(&self) -> impl Iterator<Item = Address> {
        let is_replaced = |stage: &MachineStage| stage.successor().is_some() || *stage == MachineStage::Ordering;
        self.operations.iter().filter(move |(_, record)| OpenOperation::of(record).is_some_and(|open| is_replaced(open.stage))).map(|(machine, _)| machine.clone())
    }

    pub(crate) fn successors(&self) -> impl Iterator<Item = &Successor> { self.operations.values().filter_map(|record| OpenOperation::of(record)?.stage.successor()) }
}
