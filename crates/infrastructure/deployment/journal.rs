use core::cmp::Ordering;
use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use gix_hash::ObjectId;
use ipnet::IpNet;
use jiff::Timestamp;
use oci_spec::image::{Digest, Platform};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::machine::Asset;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind};
use zirbana_state::StateFailure;
use zirbana_state::records::{Fingerprint, Revision};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITY]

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
    Publish,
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
    #[display("routes of {owner} on {machine}")]
    Ingress { machine: Id<{ Kind::Machine }>, owner: Address },
    #[display("{_0}")]
    App(Id<{ Kind::App }>),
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
    #[display("disk {_0}")]
    Disk(Name),
    #[display("snapshot {_0}")]
    Snapshot(Name),
    #[display("address {_0}")]
    Address(Name),
    #[display("machine image {_0}")]
    Image(Name),
    #[display("backup of {instance}/{database}")]
    Backup { instance: Name, database: String },
    #[display("service {_0}")]
    Service(Name),
}

impl PartialOrd for OperationTarget {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Ord for OperationTarget {
    fn cmp(&self, other: &Self) -> Ordering { self.to_string().cmp(&other.to_string()) }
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
    pub(crate) const fn kind(&self) -> Kind {
        match self {
            Self::ManagedDatabase(_) => Kind::Instance,
            Self::Machine(_) | Self::Retirement(_) => Kind::Machine,
            Self::Gateway(_) | Self::GuestForwarding(_) => Kind::Forwarding,
            Self::VirtualNetwork(_) => Kind::Network,
            Self::InternetAccess(_) => Kind::Membership,
            Self::Subnet { .. } => Kind::Subnet,
            Self::Peering { .. } => Kind::Peering,
            Self::Tunnel { .. } => Kind::Tunnel,
            Self::Nat { .. } => Kind::Gateway,
            Self::SubnetRouteTable { .. } => Kind::RouteTable,
            Self::Disk(_) => Kind::Disk,
            Self::Snapshot(_) => Kind::Snapshot,
            Self::Address(_) => Kind::Address,
            Self::Image(_) => Kind::Image,
            Self::Route(_) => Kind::Route,
            _ => Kind::Release,
        }
    }
}

impl OperationId {
    pub(crate) const fn is_release(&self) -> bool { matches!((&self.target, self.action), (OperationTarget::Release, OperationAction::Apply | OperationAction::Rollback)) }

    const fn belongs_to_release(&self) -> bool {
        matches!(
            (&self.target, self.action),
            (OperationTarget::Release | OperationTarget::App(_) | OperationTarget::Artifact { .. } | OperationTarget::ArtifactReplica { .. } | OperationTarget::Process { .. }, _)
                | (OperationTarget::Machine(_), OperationAction::Apply)
        )
    }

    const fn is_exclusive(&self) -> bool { !self.belongs_to_release() && !matches!(self.target, OperationTarget::Task { .. } | OperationTarget::Seed { .. } | OperationTarget::Preview { .. }) }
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
    Workloads {
        containers: Vec<String>,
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
        digest: Fingerprint,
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

    const fn settles(&self, action: OperationAction) -> bool {
        match self {
            Self::Removed => matches!(action, OperationAction::Retire),
            Self::Task { exit, .. } => matches!(exit, Some(0)),
            Self::ProviderOperation { .. } | Self::ReleaseSource(_) | Self::ReleaseRepair { .. } | Self::Rollback { .. } => false,
            _ => !matches!(action, OperationAction::Retire),
        }
    }

    fn succeeds(&self, held: &Self) -> bool {
        match (held, self) {
            (Self::Task { container: held, exit: None }, Self::Task { container: next, .. })
            | (Self::ProviderOperation { locator: held, .. }, Self::ProviderOperation { locator: next, .. })
            | (Self::Machine { identity: held } | Self::ProviderAllocation { identity: held, .. }, Self::Machine { identity: next } | Self::ProviderAllocation { identity: next, .. }) => held == next,
            (_, Self::Removed)
            | (Self::Workloads { .. }, Self::Workloads { .. })
            | (Self::ReleaseGuard { .. } | Self::ReleaseSource(_) | Self::ReleaseRepair { .. } | Self::Rollback { .. }, Self::ReleaseGuard { .. })
            | (Self::Route { .. }, Self::Route { .. })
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
            | OperationTarget::Ingress { machine, .. }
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
pub struct Journal(#[serde_as(as = "MapPreventDuplicates<_, _>")] BTreeMap<NonZero<usize>, (OperationId, Operation)>);

impl Journal {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&OperationId, &Operation)> + Clone { self.0.values().map(|(id, operation)| (id, operation)) }

    pub fn unsettled(&self) -> impl DoubleEndedIterator<Item = (&OperationId, &Operation)> { self.iter().filter(|(_, operation)| operation.settlement.is_none()) }

    pub fn for_revision(&self, revision: Revision) -> impl DoubleEndedIterator<Item = (&OperationId, &Operation)> { self.iter().filter(move |(id, _)| id.revision == revision) }

    #[must_use]
    pub fn revisions(&self) -> BTreeMap<Revision, Vec<(&OperationId, &Operation)>> { grouped(self.iter().map(|(id, operation)| (id.revision, [(id, operation)]))) }

    #[must_use]
    pub fn get(&self, id: &OperationId) -> Option<&Operation> { self.iter().rfind(|(held, _)| *held == id).map(|(_, operation)| operation) }

    pub fn require(&self, id: &OperationId) -> Result<&Operation, StateFailure> { self.get(id).ok_or_else(|| conflict(id, "has no recorded intent")) }

    #[must_use]
    pub fn repair_source(&self, revision: Revision) -> Option<Revision> {
        let release = self.get(&OperationId { revision, target: OperationTarget::Release, action: OperationAction::Apply })?;
        let source = release.receipts.iter().find_map(|receipt| match receipt {
            NativeReceipt::ReleaseRepair { source } => Some(*source),
            _ => None,
        })?;
        self.for_revision(source).any(|(id, predecessor)| id.is_release() && predecessor.sequence < release.sequence).then_some(source)
    }

    pub fn latest_where(&self, target: &OperationTarget, matches: impl Fn(&OperationId, &Operation) -> bool) -> Option<(&OperationId, &Operation)> {
        self.iter().rfind(|(id, operation)| id.target == *target && matches(id, operation))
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
        match self.get(id) {
            Some(held) if held.machine != machine => return Err(conflict(id, "was accepted for a different machine")),
            Some(held) if receipt.as_ref().is_none_or(|prior| held.receipts.contains(prior)) => return Ok(held.request),
            Some(_) => (),
            None => {
                let open = self.unsettled().find(|(prior, _)| id.is_exclusive() && prior.is_exclusive() && prior.target == id.target);
                open.map_or(Ok(()), |(prior, held)| Err(conflict(id, format_args!("must wait. Recover pending request {} for {prior} first", held.request))))?;
                self.open(id, at, machine);
            }
        }
        self.record(id, receipt, None)
    }

    pub(crate) fn replace(&mut self, id: &OperationId, next: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Result<Uuid, StateFailure> {
        self.finish(id, OperationOutcome::Rejected { reason: "a corrected plan replaced it before anything was sent".to_owned() }, at)?;
        Ok(self.open(next, at, machine))
    }

    fn open(&mut self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Uuid {
        let (request, sequence) = (Uuid::new_v4(), self.0.last_key_value().map_or(NonZero::<usize>::MIN, |(last, _)| last.saturating_add(1)));
        self.0.insert(sequence, (id.clone(), Operation { request, sequence, at, machine, receipts: Vec::new(), settlement: None }));
        request
    }

    pub fn receive(&mut self, id: &OperationId, receipt: NativeReceipt) -> Result<(), StateFailure> { self.record(id, Some(receipt), None).map(drop) }

    pub fn finish(&mut self, id: &OperationId, outcome: OperationOutcome, at: Timestamp) -> Result<(), StateFailure> { self.record(id, None, Some(Settlement { outcome, at })).map(drop) }

    pub fn complete(&mut self, id: &OperationId, receipt: NativeReceipt, at: Timestamp) -> Result<(), StateFailure> {
        self.record(id, Some(receipt), Some(Settlement { outcome: OperationOutcome::Applied, at })).map(drop)
    }

    pub(crate) fn replace_releases(&mut self, current: Option<Revision>, at: Timestamp) {
        let repairs = core::iter::successors(current.and_then(|revision| self.repair_source(revision)), |&revision| self.repair_source(revision)).collect::<BTreeSet<_>>();
        let replaced = self.0.values_mut().filter(|(id, held)| {
            let untouched = matches!(id.target, OperationTarget::Task { .. }) && held.receipts.is_empty() && !repairs.contains(&id.revision);
            Some(id.revision) != current && held.settlement.is_none() && (id.belongs_to_release() || untouched)
        });
        replaced.for_each(|(id, held)| {
            let reason = current.map_or_else(|| "its release was withdrawn".to_owned(), |revision| format!("release {revision} replaced {}", id.revision));
            held.settlement = Some(Settlement { outcome: OperationOutcome::Rejected { reason }, at });
        });
    }

    pub(crate) fn split(self) -> BTreeMap<OperationTarget, Self> {
        self.0.into_iter().fold(BTreeMap::<_, Self>::new(), |mut held, (sequence, entry)| {
            held.entry(entry.0.target.clone()).or_default().0.insert(sequence, entry);
            held
        })
    }

    pub(crate) fn join(&mut self, part: Self) { self.0.extend(part.0); }

    fn record(&mut self, id: &OperationId, receipt: Option<NativeReceipt>, settlement: Option<Settlement>) -> Result<Uuid, StateFailure> {
        let (_, held) = self.0.values_mut().rfind(|(held, _)| held == id).ok_or_else(|| conflict(id, "has no recorded intent"))?;
        let next = receipt.filter(|next| held.receipts.last() != Some(next));
        let completes = next.as_ref().or_else(|| held.receipts.last()).is_some_and(|last| last.settles(id.action));
        let admitted = next.as_ref().is_none_or(|received| {
            let open = held.settlement.as_ref().is_none_or(|settled| settled.outcome == OperationOutcome::Applied && matches!(received, NativeReceipt::ReleaseGuard { .. }));
            open && held.receipts.iter().all(|prior| received.succeeds(prior))
        });
        admitted.ok_or_else(|| conflict(id, "cannot accept this receipt after the recorded ones"))?;
        let settles = settlement.as_ref().is_none_or(|settling| held.settlement.as_ref().map_or(completes || settling.outcome != OperationOutcome::Applied, |prior| prior.outcome == settling.outcome));
        settles.ok_or_else(|| conflict(id, "has a different result or no receipt that completes it"))?;
        held.receipts.extend(next);
        held.settlement = held.settlement.take().or(settlement);
        Ok(held.request)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn conflict(id: &OperationId, reason: impl fmt::Display) -> StateFailure { StateFailure::Conflict { subject: id.to_string(), reason: reason.to_string() } }

fn suffix(mark: &str, value: Option<impl fmt::Display>) -> impl fmt::Display { fmt::from_fn(move |output| value.as_ref().map_or(Ok(()), |held| write!(output, "{mark}{held}"))) }
