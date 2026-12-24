use core::num::NonZero;
use core::{fmt, slice};
use std::collections::{BTreeMap, BTreeSet};

use gix_hash::ObjectId;
use ipnet::IpNet;
use jiff::Timestamp;
use oci_spec::image::{Digest, Platform};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use uuid::Uuid;
use zirbana::machine::Asset;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Id, Kind};

use crate::errors::StateFailure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITY]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{at}/{id}")]
pub struct Revision {
    pub at: Timestamp,
    pub id: Uuid,
}

impl Revision {
    #[must_use]
    pub fn new(at: Timestamp) -> Self { Self { at, id: Uuid::new_v4() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{action} {target} at {revision}")]
pub struct OperationId {
    pub revision: Revision,
    pub target: OperationTarget,
    pub action: OperationAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum OperationAction {
    Build,
    Apply,
    Run,
    Create,
    Adopt,
    PowerOff,
    PowerOn,
    Resize,
    Grow,
    Attach,
    Detach,
    Capture,
    Assign,
    Replace,
    Retire,
    Retain,
    Repair,
    Publish,
    Drain,
    Backup,
    Rollback,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum OperationTarget {
    #[display("release")]
    Release,
    #[display("{_0}")]
    Machine(Id<{ Kind::Machine }>),
    #[display("retirement of {_0}")]
    Retirement(Id<{ Kind::Machine }>),
    #[display("forwarding on {_0}")]
    Gateway(Id<{ Kind::Machine }>),
    #[display("guest forwarding on {_0}")]
    GuestForwarding(Id<{ Kind::Machine }>),
    #[display("overlay membership of {_0}")]
    Overlay(Id<{ Kind::Machine }>),
    #[display("managed database {_0}")]
    ManagedDatabase(Name),
    #[display("initial contents of {instance}/{database}")]
    DatabaseSeed { instance: Name, database: String },
    #[display("artifact of {app} for {}/{}{}", platform.os(), platform.architecture(), suffix("/", platform.variant().as_ref()))]
    Artifact { app: Id<{ Kind::App }>, platform: Platform },
    #[display("artifact of {app} for {}/{}{} on {at}", platform.os(), platform.architecture(), suffix("/", platform.variant().as_ref()))]
    ArtifactReplica { app: Id<{ Kind::App }>, platform: Platform, at: Name },
    #[display("{app}.{process}{}", suffix(" replica ", *replica))]
    Task { app: Id<{ Kind::App }>, process: Name, replica: Option<NonZero<usize>> },
    #[display("{app}.{process}{} on {machine}", suffix(" replica ", *replica))]
    Process { machine: Id<{ Kind::Machine }>, app: Id<{ Kind::App }>, process: Name, replica: Option<NonZero<usize>> },
    #[display("{app}.{process} on database {database}")]
    Seed { app: Id<{ Kind::App }>, process: Name, database: DatabaseIdentity },
    #[display("preview of {repository}#{pull} for {environment}")]
    Preview { repository: NonZero<u64>, pull: NonZero<u64>, environment: Id<{ Kind::Environment }> },
    #[display("route {_0}")]
    Route(#[serde_as(as = "DisplayFromStr")] Domain),
    #[display("ingress on {_0}")]
    Ingress(Id<{ Kind::Machine }>),
    #[display("container {identity} on {machine} engine {engine}")]
    Container { machine: Id<{ Kind::Machine }>, engine: String, identity: String },
    #[display("Docker network {identity} on {machine} engine {engine}")]
    Network { machine: Id<{ Kind::Machine }>, engine: String, identity: String },
    #[display("virtual network {_0}")]
    VirtualNetwork(Name),
    #[display("internet access of {_0}")]
    InternetAccess(Name),
    #[display("subnet {network}/{subnet}")]
    Subnet { network: Name, subnet: IpNet },
    #[display("peering between {network} and {peer}")]
    Peering { network: Name, peer: Name },
    #[display("tunnel {name} in account {account}")]
    Tunnel { account: Uuid, name: String },
    #[display("NAT gateway for {network}/{subnet}")]
    Nat { network: Name, subnet: IpNet },
    #[display("route table for {network}/{subnet}")]
    SubnetRouteTable { network: Name, subnet: IpNet },
    #[display("route table attachment for {network}/{subnet}")]
    SubnetRouteAttachment { network: Name, subnet: IpNet },
    #[display("disk {_0}")]
    Disk(Name),
    #[display("snapshot {_0}")]
    Snapshot(Name),
    #[display("address {_0}")]
    Address(Name),
    #[display("machine image {_0}")]
    Image(Name),
    #[display("route to {destination} from {network}/{subnet}")]
    SubnetRoute { network: Name, subnet: IpNet, destination: IpNet },
    #[display("backup of {instance}/{database}")]
    Backup { instance: Name, database: String },
}

impl From<Asset<'_>> for OperationTarget {
    fn from(asset: Asset<'_>) -> Self {
        match asset {
            Asset::Disk(disk) => Self::Disk(disk.id.name().clone()),
            Asset::Snapshot(snapshot) => Self::Snapshot(snapshot.id.name().clone()),
            Asset::Address(address) => Self::Address(address.id.name().clone()),
            Asset::Image(image) => Self::Image(image.id.name().clone()),
        }
    }
}

impl OperationTarget {
    const fn provider(&self) -> bool {
        !matches!(
            self,
            Self::Release
                | Self::Artifact { .. }
                | Self::ArtifactReplica { .. }
                | Self::Task { .. }
                | Self::Process { .. }
                | Self::Seed { .. }
                | Self::Preview { .. }
                | Self::Route(_)
                | Self::Ingress(_)
                | Self::Container { .. }
                | Self::Network { .. }
                | Self::Backup { .. },
        )
    }
}

impl OperationId {
    pub(crate) const fn is_release(&self) -> bool { matches!((&self.target, self.action), (OperationTarget::Release, OperationAction::Apply | OperationAction::Rollback)) }

    const fn belongs_to_release(&self, held: &Operation) -> bool {
        match (&self.target, self.action) {
            (OperationTarget::Release | OperationTarget::Artifact { .. } | OperationTarget::ArtifactReplica { .. } | OperationTarget::Process { .. }, _)
            | (OperationTarget::Machine(_), OperationAction::Apply) => true,
            (OperationTarget::Task { .. }, _) => held.receipts.is_empty(),
            _ => false,
        }
    }

    const fn exclusive(&self) -> bool {
        match (&self.target, self.action) {
            (OperationTarget::Machine(_), OperationAction::Apply) => false,
            (OperationTarget::Route(_) | OperationTarget::Ingress(_) | OperationTarget::Backup { .. } | OperationTarget::Container { .. } | OperationTarget::Network { .. }, _) => true,
            (target, _) => target.provider(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{cluster}/{oid}")]
pub struct DatabaseIdentity {
    pub cluster: u64,
    pub oid: u32,
}

// --- [EVIDENCE]

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSource {
    pub repository: NonZero<u64>,
    #[serde_as(as = "DisplayFromStr")]
    pub commit: ObjectId,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum NativeReceipt {
    Artifact {
        digest: Digest,
    },
    Machine {
        identity: String,
    },
    ProviderOperation {
        locator: String,
        operation: serde_json::Value,
    },
    ProviderAllocation {
        identity: String,
        receipt: serde_json::Value,
    },
    Task {
        container: String,
        exit: Option<i64>,
    },
    Process {
        id: String,
        predecessor: Option<String>,
    },
    Preview {
        #[serde_as(as = "DisplayFromStr")]
        commit: ObjectId,
        expires: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        declaration: Option<serde_json::Value>,
    },
    ReleaseSource(ReleaseSource),
    ReleaseRepair {
        source: Revision,
    },
    ReleaseGuard {
        digest: Digest,
    },
    Rollback {
        from: Revision,
        to: Revision,
    },
    Route {
        state: serde_json::Value,
    },
    Backup {
        key: String,
    },
    Removed,
}

impl NativeReceipt {
    pub fn provider_data<T: DeserializeOwned>(&self) -> Result<Option<(&str, T)>, serde_json::Error> {
        match self {
            Self::ProviderAllocation { identity, receipt } => T::deserialize(receipt).map(|value| Some((identity.as_str(), value))),
            _ => Ok(None),
        }
    }

    fn completes(&self, id: &OperationId) -> Option<bool> {
        let (target, retires) = (&id.target, id.action == OperationAction::Retire);
        let (belongs, terminal) = match self {
            Self::Artifact { .. } => (matches!(target, OperationTarget::Artifact { .. } | OperationTarget::ArtifactReplica { .. }), true),
            Self::Machine { .. } => (matches!(target, OperationTarget::Machine(_)), true),
            Self::ProviderOperation { .. } => (target.provider(), false),
            Self::ProviderAllocation { .. } => (target.provider(), true),
            Self::Task { exit, .. } => (matches!(target, OperationTarget::Task { .. } | OperationTarget::Seed { .. }), *exit == Some(0)),
            Self::Process { .. } => (matches!(target, OperationTarget::Process { .. }), true),
            Self::Preview { .. } => (matches!(target, OperationTarget::Preview { .. }), true),
            Self::ReleaseSource(_) => (matches!((&id.target, id.action), (OperationTarget::Release, OperationAction::Apply)), false),
            Self::ReleaseRepair { source } => (matches!((&id.target, id.action), (OperationTarget::Release, OperationAction::Apply)) && source.id != id.revision.id, false),
            Self::Rollback { .. } => (matches!((&id.target, id.action), (OperationTarget::Release, OperationAction::Rollback)), false),
            Self::ReleaseGuard { .. } => (id.is_release(), true),
            Self::Route { .. } => (matches!(target, OperationTarget::Route(_) | OperationTarget::Ingress(_)), true),
            Self::Backup { .. } => (matches!(target, OperationTarget::Backup { .. }), true),
            Self::Removed => (retires, true),
        };
        belongs.then_some(terminal && retires == matches!(self, Self::Removed))
    }

    fn follows(&self, previous: &Self, target: &OperationTarget) -> bool {
        match (previous, self) {
            (Self::Task { container: held, exit: None }, Self::Task { container: identity, exit: Some(_) })
            | (Self::Machine { identity: held } | Self::ProviderAllocation { identity: held, .. }, Self::Machine { identity } | Self::ProviderAllocation { identity, .. }) => held == identity,
            (Self::Task { exit: None, .. }, Self::Task { exit: None, .. }) => matches!(target, OperationTarget::Task { .. }),
            (Self::ProviderOperation { locator: held, .. }, Self::ProviderOperation { locator, .. }) => held == locator,
            (_, Self::Removed)
            | (Self::ReleaseGuard { .. }, Self::ReleaseGuard { .. })
            | (Self::Route { .. }, Self::Route { .. })
            | (Self::ReleaseSource(_) | Self::ReleaseRepair { .. } | Self::Rollback { .. }, Self::ReleaseGuard { .. })
            | (Self::ProviderOperation { .. }, Self::ProviderAllocation { .. })
            | (Self::ProviderAllocation { .. }, Self::ProviderOperation { .. }) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum OperationOutcome {
    Applied,
    Rejected { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settlement {
    outcome: OperationOutcome,
    at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    request: Uuid,
    sequence: NonZero<usize>,
    at: Timestamp,
    machine: Option<Id<{ Kind::Machine }>>,
    receipts: Vec<NativeReceipt>,
    settlement: Option<Settlement>,
}

impl Operation {
    #[must_use]
    pub const fn request(&self) -> Uuid { self.request }

    #[must_use]
    pub const fn sequence(&self) -> NonZero<usize> { self.sequence }

    #[must_use]
    pub const fn at(&self) -> Timestamp { self.at }

    #[must_use]
    pub const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> { self.machine.as_ref() }

    #[must_use]
    pub const fn receipts(&self) -> &[NativeReceipt] { self.receipts.as_slice() }

    #[must_use]
    pub fn outcome(&self) -> Option<&OperationOutcome> { self.settlement.as_ref().map(|settled| &settled.outcome) }

    #[must_use]
    pub fn completed_at(&self) -> Option<Timestamp> { self.settlement.as_ref().map(|settled| settled.at) }

    #[must_use]
    pub fn responsible_machine<'operation>(&'operation self, id: &'operation OperationId) -> Option<&'operation Name> {
        self.machine().map(Id::name).or(match &id.target {
            OperationTarget::Machine(machine)
            | OperationTarget::Retirement(machine)
            | OperationTarget::Gateway(machine)
            | OperationTarget::GuestForwarding(machine)
            | OperationTarget::Overlay(machine)
            | OperationTarget::Ingress(machine)
            | OperationTarget::Process { machine, .. }
            | OperationTarget::Container { machine, .. }
            | OperationTarget::Network { machine, .. } => Some(machine.name()),
            OperationTarget::ArtifactReplica { at, .. } => Some(at),
            _ => None,
        })
    }
}

// --- [JOURNAL]

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Journal(#[serde_as(as = "MapPreventDuplicates<_, _>")] BTreeMap<Uuid, Vec<(OperationId, Operation)>>);

impl Journal {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn iter(&self) -> impl Iterator<Item = (&OperationId, &Operation)> { self.0.values().flatten().map(|(id, operation)| (id, operation)) }

    pub fn releases(&self) -> impl Iterator<Item = (Revision, &[(OperationId, Operation)])> { self.0.values().filter_map(|release| release.first().map(|(id, _)| (id.revision, release.as_slice()))) }

    pub fn unsettled(&self) -> impl Iterator<Item = (&OperationId, &Operation)> { self.iter().filter(|(_, operation)| operation.settlement.is_none()) }

    #[must_use]
    pub fn get(&self, id: &OperationId) -> Option<&Operation> { self.for_revision(id.revision).find_map(|(held, operation)| (held == id).then_some(operation)) }

    pub fn require(&self, id: &OperationId) -> Result<&Operation, StateFailure> { self.get(id).ok_or_else(|| conflict(id, "the operation has no persisted intent")) }

    pub fn for_revision(&self, revision: Revision) -> impl DoubleEndedIterator<Item = (&OperationId, &Operation)> {
        self.0.get(&revision.id).into_iter().flatten().filter(move |(id, _)| id.revision == revision).map(|(id, operation)| (id, operation))
    }

    #[must_use]
    pub fn repair_source(&self, revision: Revision) -> Option<Revision> {
        let release = self.get(&OperationId { revision, target: OperationTarget::Release, action: OperationAction::Apply })?;
        let source = release.receipts().iter().find_map(|receipt| match receipt {
            NativeReceipt::ReleaseRepair { source } => Some(*source),
            _ => None,
        })?;
        self.for_revision(source).any(|(id, predecessor)| id.is_release() && predecessor.sequence() < release.sequence()).then_some(source)
    }

    #[must_use]
    pub fn latest(&self, target: &OperationTarget) -> Option<(&OperationId, &Operation)> { self.latest_where(target, |_, _| true) }

    pub fn latest_where(&self, target: &OperationTarget, matches: impl Fn(&OperationId, &Operation) -> bool) -> Option<(&OperationId, &Operation)> {
        self.iter().filter(|(id, operation)| &id.target == target && matches(id, operation)).max_by_key(|(_, operation)| operation.sequence())
    }

    #[must_use]
    pub fn current(&self, target: &OperationTarget) -> Option<(&OperationId, &Operation)> {
        let standing = self.latest_where(target, |_, held| !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. })));
        standing.filter(|(id, held)| id.action != OperationAction::Retire || held.outcome().is_none())
    }

    #[must_use]
    pub fn unsettled_for(&self, target: &OperationTarget, action: OperationAction) -> Option<(&OperationId, &Operation)> {
        self.latest_where(target, |id, operation| id.action == action && operation.settlement.is_none())
    }

    pub fn intend(&mut self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Result<Uuid, StateFailure> { self.begin(id, at, machine, None) }

    pub(crate) fn begin(&mut self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>, receipt: Option<NativeReceipt>) -> Result<Uuid, StateFailure> {
        if self.0.get(&id.revision.id).and_then(|entries| entries.first()).is_some_and(|(prior, _)| prior.revision != id.revision) {
            return Err(conflict(id, "the revision identifier was already used with a different start time"));
        }
        match self.get(id) {
            Some(held) if held.machine != machine => Err(conflict(id, "the operation was accepted for a different machine")),
            Some(held) if receipt.as_ref().is_none_or(|prior| held.receipts.contains(prior)) => Ok(held.request),
            Some(held) => {
                let request = held.request;
                self.record(id, receipt, None).map(|()| request)
            }
            None => match id.exclusive().then(|| self.unsettled().find(|(prior, _)| prior.target == id.target && prior.exclusive())).flatten() {
                Some((prior, operation)) => Err(conflict(id, format_args!("recover pending request {} for {prior} before changing this resource", operation.request))),
                None => {
                    let sequence = NonZero::<usize>::MIN.checked_add(self.0.values().map(Vec::len).sum()).ok_or_else(|| conflict(id, "the journal has exhausted its operation sequence"))?;
                    let mut operation = Operation { request: Uuid::new_v4(), sequence, at, machine, receipts: Vec::new(), settlement: None };
                    apply_record(&mut operation, id, receipt, None)?;
                    let request = operation.request;
                    self.0.entry(id.revision.id).or_default().push((id.clone(), operation));
                    Ok(request)
                }
            },
        }
    }

    pub fn receive(&mut self, id: &OperationId, receipt: NativeReceipt) -> Result<(), StateFailure> { self.record(id, Some(receipt), None) }

    pub fn finish(&mut self, id: &OperationId, outcome: OperationOutcome, at: Timestamp) -> Result<(), StateFailure> { self.record(id, None, Some(Settlement { outcome, at })) }

    pub fn complete(&mut self, id: &OperationId, receipt: NativeReceipt, at: Timestamp) -> Result<(), StateFailure> {
        self.record(id, Some(receipt), Some(Settlement { outcome: OperationOutcome::Applied, at }))
    }

    pub(super) fn replace_releases(&mut self, current: Option<Revision>, at: Timestamp) {
        let reason = |previous| current.map_or_else(|| "its release was withdrawn".to_owned(), |revision| format!("release {revision} replaced {previous}"));
        let repairs = core::iter::successors(current.and_then(|revision| self.repair_source(revision)), |&revision| self.repair_source(revision)).collect::<BTreeSet<_>>();
        let replaced = self.0.values_mut().flatten().filter(|(id, held)| {
            Some(id.revision) != current
                && held.settlement.is_none()
                && id.belongs_to_release(held)
                && !(matches!((&id.target, id.action), (OperationTarget::Task { .. }, OperationAction::Run)) && repairs.contains(&id.revision))
        });
        replaced.for_each(|(id, held)| held.settlement = Some(Settlement { outcome: OperationOutcome::Rejected { reason: reason(id.revision) }, at }));
    }

    fn record(&mut self, id: &OperationId, receipt: Option<NativeReceipt>, settlement: Option<Settlement>) -> Result<(), StateFailure> {
        let held = self.0.get_mut(&id.revision.id).into_iter().flatten().find_map(|(held, operation)| (held == id).then_some(operation));
        apply_record(held.ok_or_else(|| conflict(id, "the operation has no persisted intent"))?, id, receipt, settlement)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn apply_record(Operation { receipts, settlement: settled, .. }: &mut Operation, id: &OperationId, receipt: Option<NativeReceipt>, settlement: Option<Settlement>) -> Result<(), StateFailure> {
    let advance = receipt.filter(|next| receipts.last() != Some(next));
    let predecessors = match (&id.target, receipts.as_slice()) {
        (OperationTarget::Task { .. }, [.., last]) => slice::from_ref(last),
        _ => receipts.as_slice(),
    };
    if let Some(next) = &advance
        && (settled.as_ref().is_some_and(|prior| !matches!((&prior.outcome, next), (OperationOutcome::Applied, NativeReceipt::ReleaseGuard { .. })))
            || next.completes(id).is_none()
            || !predecessors.iter().all(|prior| next.follows(prior, &id.target)))
    {
        return Err(conflict(id, "the receipt conflicts with the recorded evidence or the operation target"));
    }
    let settles = settlement.as_ref().is_none_or(|next| match settled {
        Some(prior) => prior.outcome == next.outcome,
        None => next.outcome != OperationOutcome::Applied || advance.as_ref().or_else(|| receipts.last()).and_then(|last| last.completes(id)) == Some(true),
    });
    settles.ok_or_else(|| conflict(id, "the result conflicts with a previous completion or lacks native evidence"))?;
    receipts.extend(advance);
    *settled = settled.take().or(settlement);
    Ok(())
}

fn conflict(id: &OperationId, reason: impl fmt::Display) -> StateFailure { StateFailure::Operation { id: Box::new(id.clone()), reason: reason.to_string() } }

fn suffix(mark: &str, value: Option<impl fmt::Display>) -> impl fmt::Display { fmt::from_fn(move |output| value.as_ref().map_or(Ok(()), |held| write!(output, "{mark}{held}"))) }
