use core::num::NonZero;
use std::collections::BTreeMap;

use gix_hash::ObjectId;
use ipnet::IpNet;
use jiff::Timestamp;
use oci_spec::image::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use uuid::Uuid;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::machine::StorageDisposition;
use zirbana_document::names::{Domain, Name};

use crate::bucket::Revision;
use crate::error::{JournalConflict, StateError};

// --- [IDENTITY] ------------------------------------------------------------------------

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
    #[display("forwarding on {_0}")]
    Gateway(Id<{ Kind::Machine }>),
    #[display("guest forwarding on {_0}")]
    GuestForwarding(Id<{ Kind::Machine }>),
    #[display("artifact of {app} for {platform:?}")]
    Artifact { app: Id<{ Kind::App }>, platform: Platform },
    #[display("artifact of {app} for {platform:?} on {at}")]
    ArtifactReplica { app: Id<{ Kind::App }>, platform: Platform, at: Name },
    #[display("{app}.{process} replica {replica:?}")]
    Task { app: Id<{ Kind::App }>, process: Name, replica: Option<NonZero<usize>> },
    #[display("{app}.{process} replica {replica:?} on {machine}")]
    Process { machine: Id<{ Kind::Machine }>, app: Id<{ Kind::App }>, process: Name, replica: Option<NonZero<usize>> },
    #[display("{app}.{process} on database {database:?}")]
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

impl OperationTarget {
    const fn provider(&self) -> bool {
        matches!(
            self,
            Self::Machine(_)
                | Self::VirtualNetwork(_)
                | Self::Subnet { .. }
                | Self::SubnetRoute { .. }
                | Self::Peering { .. }
                | Self::Tunnel { .. }
                | Self::Nat { .. }
                | Self::SubnetRouteTable { .. }
                | Self::SubnetRouteAttachment { .. }
                | Self::Gateway(_)
                | Self::GuestForwarding(_)
                | Self::Disk(_)
                | Self::Snapshot(_)
                | Self::Address(_)
                | Self::Image(_),
        )
    }
}

impl OperationId {
    const fn native_mutation(&self) -> bool {
        self.target.provider()
            && matches!(
                self.action,
                OperationAction::Create
                    | OperationAction::Adopt
                    | OperationAction::PowerOff
                    | OperationAction::PowerOn
                    | OperationAction::Resize
                    | OperationAction::Grow
                    | OperationAction::Attach
                    | OperationAction::Detach
                    | OperationAction::Capture
                    | OperationAction::Assign
                    | OperationAction::Replace
                    | OperationAction::Retire
                    | OperationAction::Repair,
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseIdentity {
    pub cluster: u64,
    pub oid: u32,
}

// --- [EVIDENCE] ------------------------------------------------------------------------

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
        action: Option<String>,
    },
    ProviderAllocation {
        identity: String,
        receipt: serde_json::Value,
    },
    Retirement {
        identity: String,
        storage: StorageDisposition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allocation: Option<Uuid>,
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
    const fn for_target(&self, target: &OperationTarget) -> bool {
        match self {
            Self::ProviderAllocation { .. } => target.provider(),
            Self::Removed => target.provider() || matches!(target, OperationTarget::Container { .. } | OperationTarget::Network { .. } | OperationTarget::Route(_) | OperationTarget::Preview { .. }),
            _ => matches!(
                (self, target),
                (Self::Artifact { .. }, OperationTarget::Artifact { .. } | OperationTarget::ArtifactReplica { .. })
                    | (Self::Machine { .. } | Self::Retirement { .. }, OperationTarget::Machine(_))
                    | (Self::Task { .. }, OperationTarget::Task { .. } | OperationTarget::Seed { .. })
                    | (Self::Process { .. }, OperationTarget::Process { .. })
                    | (Self::Preview { .. }, OperationTarget::Preview { .. })
                    | (Self::ReleaseSource(_) | Self::ReleaseGuard { .. } | Self::Rollback { .. }, OperationTarget::Release)
                    | (Self::Route { .. }, OperationTarget::Route(_) | OperationTarget::Ingress(_))
                    | (Self::Backup { .. }, OperationTarget::Backup { .. }),
            ),
        }
    }

    fn follows(&self, previous: &Self) -> bool {
        match (previous, self) {
            (Self::Task { container: held, exit: status }, Self::Task { container, exit }) => held == container && status.is_none() && exit.is_some(),
            (Self::Machine { identity: held, .. } | Self::ProviderAllocation { identity: held, .. }, Self::Machine { identity, .. } | Self::ProviderAllocation { identity, .. }) => held == identity,
            (Self::Retirement { identity: held, .. }, Self::ProviderAllocation { identity, .. }) => held == identity,
            (Self::ReleaseSource(_) | Self::ReleaseGuard { .. } | Self::Rollback { .. }, Self::ReleaseSource(_) | Self::ReleaseGuard { .. } | Self::Rollback { .. }) =>
                core::mem::discriminant(previous) != core::mem::discriminant(self),
            (Self::Preview { commit: previous, expires: due, declaration: None }, Self::Preview { commit, expires, declaration: Some(_) }) => previous == commit && due == expires,
            (Self::Route { .. }, Self::Route { .. }) | (Self::Preview { .. } | Self::Route { .. } | Self::ProviderAllocation { .. } | Self::Retirement { .. }, Self::Removed) => true,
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
    at: Timestamp,
    machine: Option<Id<{ Kind::Machine }>>,
    receipts: Vec<NativeReceipt>,
    settlement: Option<Settlement>,
}

impl Operation {
    #[must_use]
    pub const fn request(&self) -> Uuid { self.request }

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

    fn completed(&self, id: &OperationId) -> bool {
        let receipt = self.receipts.last().filter(|receipt| receipt.for_target(&id.target));
        match (id.action, receipt) {
            (OperationAction::Retire, Some(NativeReceipt::Removed)) => true,
            (OperationAction::Retire, _) | (_, None) => false,
            (_, Some(NativeReceipt::Task { exit, .. })) => *exit == Some(0),
            (_, Some(NativeReceipt::ReleaseSource(_) | NativeReceipt::Rollback { .. } | NativeReceipt::Retirement { .. } | NativeReceipt::Removed)) => false,
            (_, Some(_)) => true,
        }
    }
}

// --- [JOURNAL] -------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Journal(#[serde_as(as = "MapPreventDuplicates<_, _>")] BTreeMap<Uuid, Vec<(OperationId, Operation)>>);

impl Journal {
    #[must_use]
    pub fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn iter(&self) -> impl Iterator<Item = (&OperationId, &Operation)> { self.0.values().flatten().map(|(id, operation)| (id, operation)) }

    pub fn releases(&self) -> impl Iterator<Item = (Revision, &[(OperationId, Operation)])> { self.0.values().filter_map(|release| release.first().map(|(id, _)| (id.revision, release.as_slice()))) }

    pub fn unsettled(&self) -> impl Iterator<Item = (&OperationId, &Operation)> { self.iter().filter(|(_, operation)| operation.settlement.is_none()) }

    #[must_use]
    pub fn get(&self, id: &OperationId) -> Option<&Operation> { self.0.get(&id.revision.id)?.iter().find_map(|(key, operation)| (key == id).then_some(operation)) }

    pub(super) fn intend(&mut self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Result<Uuid, StateError> {
        match self.get(id) {
            Some(held) if held.machine == machine => Ok(held.request),
            Some(_) => Err(conflict(id, JournalConflict::Placement)),
            None => {
                let pending = id.native_mutation().then_some(()).and_then(|()| self.unsettled().find(|(prior, _)| prior.target == id.target && prior.native_mutation()));
                match pending {
                    Some((prior, operation)) => Err(conflict(id, JournalConflict::Pending { request: operation.request, prior: Box::new(prior.clone()) })),
                    None => {
                        let request = Uuid::new_v4();
                        self.0.entry(id.revision.id).or_default().push((id.clone(), Operation { request, at, machine, receipts: Vec::new(), settlement: None }));
                        Ok(request)
                    }
                }
            }
        }
    }

    pub(super) fn receive(&mut self, id: &OperationId, receipt: NativeReceipt) -> Result<(), StateError> {
        let operation = self.operation(id)?;
        match &operation.receipts[..] {
            prior if prior.contains(&receipt) => Ok(()),
            prior
                if receipt.for_target(&id.target)
                    && (operation.settlement.is_none()
                        || operation.outcome() == Some(&OperationOutcome::Applied) && matches!(&receipt, NativeReceipt::Preview { declaration: Some(_), .. }) && !prior.is_empty())
                    && prior.iter().all(|previous| receipt.follows(previous)) =>
            {
                operation.receipts.push(receipt);
                Ok(())
            }
            _ => Err(conflict(id, JournalConflict::Receipt)),
        }
    }

    pub(super) fn finish(&mut self, id: &OperationId, outcome: OperationOutcome, at: Timestamp) -> Result<(), StateError> {
        let operation = self.operation(id)?;
        match operation.outcome() {
            Some(held) if *held == outcome => Ok(()),
            None if outcome != OperationOutcome::Applied || operation.completed(id) => {
                operation.settlement = Some(Settlement { outcome, at });
                Ok(())
            }
            _ => Err(conflict(id, JournalConflict::Outcome)),
        }
    }

    fn operation(&mut self, id: &OperationId) -> Result<&mut Operation, StateError> {
        self.0.get_mut(&id.revision.id).and_then(|release| release.iter_mut().find_map(|(key, operation)| (key == id).then_some(operation))).ok_or_else(|| conflict(id, JournalConflict::Missing))
    }
}

fn conflict(id: &OperationId, issue: JournalConflict) -> StateError { StateError::Operation { id: Box::new(id.clone()), issue } }
