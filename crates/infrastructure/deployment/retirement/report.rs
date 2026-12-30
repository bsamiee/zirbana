use core::error::Error;
use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::machine::StorageDisposition;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind};
use zirbana_accounts::{ObjectReference, Provider};
use zirbana_compute::machines::{DiskRetention, Lifecycle, MachineDisk, PowerState};
use zirbana_dns::records::RecordSet;
use zirbana_state::records::Fingerprint;

use crate::continuity::recovery::former::Retention;
use crate::state::volumes::Volumes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Target {
    #[display("{_0}")]
    #[from]
    Resource(Address),
    #[display("container {name} on {machine}")]
    Container { machine: Id<{ Kind::Machine }>, name: String, id: String },
    #[display("Docker network {name} on {machine}")]
    Network { machine: Id<{ Kind::Machine }>, name: String, id: String },
    #[display("volume {name} on {machine}")]
    Volume { machine: Id<{ Kind::Machine }>, name: String },
    #[display("{name} in {cluster}")]
    Program { cluster: Id<{ Kind::Cluster }>, name: String },
}

impl Target {
    pub(super) const fn resource(&self) -> Option<&Address> {
        match self {
            Self::Resource(address) => Some(address),
            Self::Container { .. } | Self::Network { .. } | Self::Volume { .. } | Self::Program { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProviderImpact {
    pub provider: Provider,
    pub id: String,
    pub immutable_id: String,
    pub storage: StorageDisposition,
    pub volumes: BTreeSet<Address>,
    pub allocation: Option<Allocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Allocation {
    pub power: PowerState,
    pub lifecycle: Lifecycle,
    pub disks: Vec<MachineDisk>,
}

impl Allocation {
    fn disks_to(&self, retention: DiskRetention) -> impl Iterator<Item = &MachineDisk> { self.disks.iter().filter(move |disk| disk.retention == retention) }
}

impl ProviderImpact {
    fn confirms(&self, found: &Self) -> bool {
        let is_named = |held: &Allocation| self.allocation.as_ref().is_some_and(|named| held.disks_to(DiskRetention::Delete).all(|disk| named.disks.contains(disk)));
        (self.provider, &self.id, &self.immutable_id, self.storage) == (found.provider, &found.id, &found.immutable_id, found.storage)
            && found.allocation.as_ref().is_none_or(is_named)
            && found.volumes.is_subset(&self.volumes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Container(ContainerRemoval),
    Network(NetworkRemoval),
    Units,
    Machine(ProviderImpact),
    Host(HostCleanup),
    Records(BTreeSet<RecordSet>),
    Object(Option<String>),
    Order { object: Box<ObjectReference>, is_adopted: bool, found: Option<String>, machine: Option<Box<ProviderImpact>> },
    Storage { deleted: BTreeMap<Name, Volumes>, forgotten: Volumes, data: BTreeSet<Address>, identities: BTreeSet<(String, Fingerprint)> },
    Program(ProgramRemoval),
    Claim(VolumeClaimRemoval),
    Cluster(ClusterRemoval),
    Abandoned(Address),
}

impl Settlement {
    pub(super) fn unavailable(error: impl Error) -> Self { Self::Unavailable(Report::new(error).to_string()) }
}

impl Effect {
    pub(super) fn is_confirmed(&self, found: &Self) -> bool {
        match (self, found) {
            (Self::Records(reviewed), Self::Records(found)) => found.is_subset(reviewed),
            (Self::Machine(reviewed), Self::Machine(found)) => reviewed.confirms(found),
            (Self::Host(reviewed), Self::Host(current)) => reviewed.is_confirmed(current),
            (Self::Object(_) | Self::Cluster(_), Self::Object(None)) => true,
            (Self::Order { object: reviewed, is_adopted: was_adopted, found: expected, machine: planned }, Self::Order { object, is_adopted, found, machine }) =>
                (reviewed, was_adopted) == (object, is_adopted)
                    && (found.is_none() || found == expected)
                    && match (planned, machine) {
                        (Some(planned), Some(machine)) => planned.confirms(machine),
                        (None, None) => true,
                        _ => false,
                    },
            (Self::Network(reviewed), Self::Network(current)) => current.before.is_subset(&reviewed.before),
            (Self::Storage { deleted, forgotten, data, identities }, Self::Storage { deleted: removed, forgotten: lost, data: left, identities: current }) =>
                (deleted, forgotten) == (removed, lost) && left.is_subset(data) && current.is_subset(identities),
            (Self::Container(reviewed), Self::Container(current)) => reviewed.is_confirmed(current),
            (Self::Program(reviewed), Self::Program(current)) => reviewed.is_confirmed(current),
            (reviewed, found) => reviewed == found,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[display("currently declared")]
    Declared,
    #[display("it holds the data of {}, which stays until `destroy --delete` names it", _0.iter().format(", "))]
    Data(BTreeSet<Address>),
    #[display("it holds what {_0} stored. Name {_0} with `--delete`")]
    Stored(Address),
    #[display("no record names an owner of its data{}", _0.as_ref().map_or_default(|container| format!(", which {container} stored")))]
    Unrecorded(Option<String>),
    #[display("owned by a development session")]
    Session,
    #[display("an ingress controller owns its traffic. Apply a definition without its route first")]
    Ingress,
    #[display("the ingress controller goes with `destroy --workloads`, or when `apply` withdraws its last route")]
    IngressOwner,
    #[display("a rollback or an unfinished release needs it")]
    Recovery,
    #[display("its replacement is unfinished. `apply` finishes it")]
    Transition,
    #[display("its labels name no process, service or container of a definition. Remove it with Docker")]
    Unidentified,
    #[display("it was started with `--rm`, so Docker would delete its anonymous volumes when it stops")]
    AutoRemove,
    #[display("{} still uses it", _0.iter().format(", "))]
    Attached(BTreeSet<String>),
    #[display("containers of {_0} are still on it. A later `destroy` removes it once they are gone")]
    Shared(String),
    #[display("its archives stay in {store} under `{prefix}`, and nothing expires them now. `backup list` and `backup remove` reach them only while the environment is declared")]
    Archived { store: Box<str>, prefix: Box<str> },
    #[display("{}", super::protected(_0))]
    Protected(Address),
    #[display("{object} is in use by {}. Run this command again once those uses have ended", users.iter().format(", "))]
    Granted { object: Box<Address>, users: BTreeSet<EnvironmentAddress> },
    #[display("{_0} {_1}")]
    Restoring(Box<Address>, Retention),
    #[display("its provider no longer has its server. Drop it from `machines`, and list a server this environment created in `retireMachines` for `destroy` to forget it")]
    Vanished,
    #[display("the definition dropped it, so nothing on it was read. Declare it again to remove what still runs there")]
    Undeclared,
    #[display("the definition dropped it while it holds {}. Declare it again to move or delete them, or forget its data with `destroy --delete`", _0.iter().format(", "))]
    Holding(BTreeSet<Address>),
    #[display("{} can only be reached through it. Remove or forget what is behind it first, or in the same command", _0.iter().format(", "))]
    Crossed(BTreeSet<Address>),
    #[display("the definition dropped it, and the next `apply` starts {} on another machine", _0.iter().format(", "))]
    Moving(BTreeSet<Address>),
    #[display("the definition dropped it and its server {_0} stays. List it in `retireMachines` for `destroy` to retire it")]
    Unretired(String),
    #[display("the definition dropped it and the order of its server has no result yet. Declare it again for `apply` to settle the order")]
    Ordered,
    #[display("{_0}")]
    Unnamed(String),
    #[display("{_0}")]
    Stated(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Settlement {
    Removed,
    Absent,
    Forgotten,
    Released,
    Emptied,
    Kept(Reason),
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Outcome {
    pub target: Target,
    pub settlement: Settlement,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Outcome {
    pub(super) fn kept(target: impl Into<Target>, reason: Reason) -> Self { Self { target: target.into(), settlement: Settlement::Kept(reason) } }

    pub(super) fn unavailable(target: impl Into<Target>, error: impl Error) -> Self { Self { target: target.into(), settlement: Settlement::unavailable(error) } }

    pub(super) const fn blocks_retirement(&self) -> bool {
        matches!(
            self.settlement,
            Settlement::Unavailable(_)
                | Settlement::Kept(
                    Reason::Ingress
                        | Reason::Transition
                        | Reason::Unidentified
                        | Reason::AutoRemove
                        | Reason::Attached(_)
                        | Reason::Holding(_)
                        | Reason::Crossed(_)
                        | Reason::Moving(_)
                        | Reason::Unretired(_)
                        | Reason::Ordered
                )
        )
    }

    pub(super) const fn is_unresolved(&self) -> bool {
        matches!(self.settlement, Settlement::Kept(Reason::Unnamed(_))) || self.blocks_retirement() && !matches!(self.settlement, Settlement::Kept(Reason::Moving(_)))
    }

    pub(super) fn blocks_provider(&self, retiring: &BTreeSet<Address>) -> bool {
        let is_retiring = matches!(&self.target, Target::Resource(address) if retiring.contains(address));
        !is_retiring && self.blocks_retirement() || self.settlement == Settlement::Kept(Reason::Recovery)
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { target, settlement } = self;
        match settlement {
            Settlement::Removed => write!(out, "removed {target}"),
            Settlement::Absent => write!(out, "{target} was already absent"),
            Settlement::Forgotten => write!(out, "forgot {target}, and deleted nothing"),
            Settlement::Released => write!(out, "released {target}, whose adoption failed, and deleted nothing"),
            Settlement::Emptied => write!(out, "emptied {target}, whose server runs on"),
            Settlement::Kept(reason) => write!(out, "kept {target}: {reason}"),
            Settlement::Unavailable(error) => write!(out, "{target}: {error}"),
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Container(removal) => removal.fmt(out),
            Self::Network(removal) => removal.fmt(out),
            Self::Units => out.write_str("stop and remove what the supervisor runs for it"),
            Self::Machine(ProviderImpact { provider, id, allocation: None, .. }) => write!(out, "forget {provider} server {id}, which its provider no longer holds"),
            Self::Machine(ProviderImpact { provider, id, allocation: Some(Allocation { lifecycle: Lifecycle::Prepaid, .. }), .. }) =>
                write!(out, "turn off the renewal of {provider} server {id}. It runs until its paid term ends, and its disk goes with it"),
            Self::Machine(ProviderImpact { provider, id, allocation: Some(held), .. }) => {
                let removal = if held.lifecycle == Lifecycle::Ephemeral || held.power == PowerState::Stopped { "delete" } else { "stop and delete" };
                write!(out, "{removal} {provider} server {id} ({})", held.power)?;
                held.disks_to(DiskRetention::Delete).try_for_each(|disk| match &disk.id {
                    Some(disk) => write!(out, ", and erase its boot disk {disk}"),
                    None => out.write_str(", and erase its boot disk"),
                })?;
                match held.disks_to(DiskRetention::Retain).filter_map(|disk| disk.id.as_deref()).collect::<Vec<_>>().as_slice() {
                    [] => Ok(()),
                    kept => write!(out, ". It leaves {}, which can cost money", kept.iter().format(", ")),
                }
            }
            Self::Host(cleanup) => cleanup.fmt(out),
            Self::Program(removal) => removal.program.fmt(out),
            Self::Claim(removal) => removal.fmt(out),
            Self::Cluster(removal) => removal.fmt(out),
            Self::Records(records) if records.is_empty() => out.write_str("forget it, as nothing written here is left in its zone"),
            Self::Records(records) => write!(out, "withdraw {}", records.iter().map(RecordSet::key).format(", ")),
            Self::Object(Some(object)) => write!(out, "delete {object}"),
            Self::Order { object, is_adopted, found, machine } => {
                match (machine, found) {
                    (Some(machine), _) => write!(out, "{}", Self::Machine(machine.as_ref().clone()))?,
                    (None, Some(found)) if *is_adopted => write!(out, "release {found}, whose adoption failed, and delete nothing")?,
                    (None, Some(found)) => write!(out, "delete {found} of the failed order")?,
                    (None, None) => write!(out, "forget {}, which its provider no longer holds", object.identity.id)?,
                }
                object.scope.iter().try_for_each(|scope| write!(out, " at {}", scope.provider))?;
                object.account.iter().try_for_each(|account| write!(out, " in account {account}"))
            }
            Self::Storage { deleted, forgotten, data, .. } => {
                let deletions = deleted.values().flat_map(Volumes::iter).map(|volume| match volume.directory() {
                    Some((disk, directory)) => format!("delete volume {} holding {} and its directory {directory} on {disk}", volume.name(), volume.owner()),
                    None => format!("delete volume {} holding {volume}", volume.name()),
                });
                let left = forgotten.iter().map(|volume| format!("forget volume {} holding {volume} and leave its files on the machine", volume.name()));
                write!(out, "{}", deletions.chain(left).format(", "))?;
                data.iter().try_for_each(|owner| write!(out, ", including {owner}"))
            }
            Self::Abandoned(machine) => write!(out, "forget it, as {machine} left the definition. What is on that server stays there"),
            Self::Object(None) => out.write_str("forget it, as its provider holds none"),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use super::clusters::{ClusterRemoval, ProgramRemoval, Running, VolumeClaimRemoval};
pub use super::hosts::{HostCleanup, HostSetting};
pub use super::workloads::{ContainerRemoval, NetworkRemoval, Stage};
