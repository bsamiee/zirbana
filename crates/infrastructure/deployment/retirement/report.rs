use core::error::Error;
use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerStateStatusEnum;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind};
use zirbana_accounts::Provider;
use zirbana_compute::machines::{DiskRetention, Lifecycle, MachineDisk, PowerState};
use zirbana_dns::records::RecordSet;
use zirbana_state::records::Fingerprint;

use crate::continuity::recovery::Retention;
use crate::machines::removal::Uninstall;
use crate::state::volumes::Volumes;
use crate::state::work::steps::StepKind;
use crate::{Classified, DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUBJECTS]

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
    pub(super) const fn resource(&self) -> Option<&Address> { if let Self::Resource(address) = self { Some(address) } else { None } }

    pub(super) fn id(&self) -> Option<&str> { if let Self::Container { id, .. } | Self::Network { id, .. } = self { Some(id) } else { None } }

    pub(super) fn place(&self) -> Option<Address> {
        match self {
            Self::Resource(address) => address.on_machine().0.map(|machine| StepKind::Machine(machine).into()).filter(|machine| machine != address),
            Self::Container { machine, .. } | Self::Network { machine, .. } | Self::Volume { machine, .. } => Some(machine.into()),
            Self::Program { cluster, .. } => Some(cluster.into()),
        }
    }

    pub(super) fn step(&self, effect: &Effect) -> Address {
        match self {
            Self::Resource(address) => address.clone(),
            Self::Container { machine, .. } if effect.is_service() => StepKind::Services(machine.name()).into(),
            Self::Container { machine, .. } => StepKind::MachineRelease(machine.name()).into(),
            Self::Network { machine, .. } | Self::Volume { machine, .. } => StepKind::Runtime(machine.name()).into(),
            Self::Program { cluster, .. } => StepKind::ClusterRelease(cluster.name()).into(),
        }
    }
}

// --- [REMOVALS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Removal {
    pub target: Target,
    pub effect: Effect,
    #[schemars(description = "Step of the run that removes it")]
    pub step: Address,
    #[schemars(description = "Steps that end before this one begins")]
    pub after: BTreeSet<Address>,
}

impl fmt::Display for Removal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}: {}", self.target, self.effect) }
}

// --- [EFFECTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Container {
        owner: Option<Address>,
        #[schemars(description = "Containers that end first, as they use this one")]
        before: BTreeSet<String>,
        #[schemars(with = "Option<String>")]
        status: Option<ContainerStateStatusEnum>,
        volumes: BTreeSet<String>,
    },
    Network(BTreeSet<String>),
    Volume,
    Program {
        owner: Option<Address>,
        program: Program,
    },
    Units,
    Server(ServerRemoval),
    Host {
        engine: Uninstall,
        settings: BTreeSet<HostSetting>,
    },
    Records(BTreeSet<RecordSet>),
    Object(Option<String>),
    Release(String),
    Storage {
        deleted: BTreeMap<Name, Volumes>,
        forgotten: Volumes,
        data: BTreeSet<Address>,
        identities: BTreeSet<(String, Fingerprint)>,
    },
    Claim {
        cluster: Id<{ Kind::Cluster }>,
        name: String,
        uid: String,
    },
    Forgotten(Forgotten),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ClusterProgram")]
pub enum Program {
    #[display("end it and its {copies} copies")]
    Version { copies: u32 },
    #[display("remove it ({progress})")]
    Task { uid: String, progress: String },
}

impl Program {
    fn uid(&self) -> Option<&str> { if let Self::Task { uid, .. } = self { Some(uid) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Forgotten {
    #[display("as {_0} left the definition. What is on that server stays there")]
    Machine(Address),
    #[display("and leave its namespace to whoever made that")]
    Namespace,
    #[display("as it does not answer{}", if _0.is_empty() { String::new() } else { format!(". What is there stays, and nothing removes it later: {}", _0.iter().format(", ")) })]
    Cluster(BTreeSet<Address>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HostSetting {
    #[display("mounts of shared filesystems")]
    Mounts,
    #[display("NFS exports")]
    Exports,
    #[display("firewall rules")]
    Firewall,
    #[display("kernel settings at boot")]
    Sysctls,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ServerRemoval {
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

impl ServerRemoval {
    fn is_confirmed(&self, current: &Self) -> bool {
        let is_named = |held: &Allocation| self.allocation.as_ref().is_some_and(|named| held.disks_to(DiskRetention::Delete).all(|disk| named.disks.contains(disk)));
        (self.provider, &self.id, &self.immutable_id, self.storage) == (current.provider, &current.id, &current.immutable_id, current.storage)
            && current.allocation.as_ref().is_none_or(is_named)
            && current.volumes.is_subset(&self.volumes)
    }
}

impl fmt::Display for ServerRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { provider, id, allocation, .. } = self;
        match allocation {
            None => write!(out, "forget {provider} server {id}, which its provider no longer holds"),
            Some(Allocation { lifecycle: Lifecycle::Prepaid, .. }) => write!(out, "turn off the renewal of {provider} server {id}. It runs until its paid term ends, and its disk goes with it"),
            Some(held) => {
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
        }
    }
}

impl Effect {
    pub(super) const fn owner(&self) -> Option<&Address> { if let Self::Container { owner, .. } | Self::Program { owner, .. } = self { owner.as_ref() } else { None } }

    pub(super) fn users(&self) -> impl Iterator<Item = &str> {
        let users = if let Self::Container { before, .. } | Self::Network(before) = self { Some(before) } else { None };
        users.into_iter().flatten().map(String::as_str)
    }

    pub(super) fn is_service(&self) -> bool { self.owner().is_some_and(|owner| owner.kind() == Kind::Instance) }

    pub(super) fn is_recorded(&self, step: &Address) -> bool {
        let is_observed = matches!(self, Self::Container { .. } | Self::Network(_) | Self::Volume | Self::Program { .. } | Self::Units | Self::Host { .. });
        !is_observed && *self != Self::Forgotten(Forgotten::Machine(step.clone()))
    }

    pub(super) fn is_confirmed(&self, current: &Self) -> bool {
        match (self, current) {
            (Self::Container { owner, before, status, volumes }, Self::Container { owner: holder, before: users, status: now, volumes: left }) =>
                owner == holder && (status == now || *now != Some(ContainerStateStatusEnum::RUNNING)) && users.is_subset(before) && left.is_subset(volumes),
            (Self::Network(members), Self::Network(current)) => current.is_subset(members),
            (Self::Program { owner, program }, Self::Program { owner: holder, program: current }) => (owner, program.uid()) == (holder, current.uid()),
            (Self::Server(reviewed), Self::Server(current)) => reviewed.is_confirmed(current),
            (Self::Host { engine, settings }, Self::Host { engine: current, settings: left }) => left.is_subset(settings) && engine.is_confirmed(current),
            (Self::Records(reviewed), Self::Records(current)) => current.is_subset(reviewed),
            (Self::Server(_) | Self::Object(_) | Self::Forgotten(Forgotten::Namespace | Forgotten::Cluster(_)), Self::Object(None)) => true,
            (Self::Storage { deleted, forgotten, data, identities }, Self::Storage { deleted: removed, forgotten: lost, data: left, identities: current }) =>
                (deleted, forgotten) == (removed, lost) && left.is_subset(data) && current.is_subset(identities),
            (reviewed, current) => reviewed == current,
        }
    }

    pub(super) fn settlement(&self) -> Settlement {
        match self {
            Self::Server(ServerRemoval { allocation: Some(Allocation { lifecycle: Lifecycle::Prepaid, .. }), .. }) =>
                Settlement::Kept(Reason::Stated("its renewal is off, so it runs until its paid term ends. Its record is gone".to_owned())),
            Self::Host { .. } => Settlement::Emptied,
            Self::Object(None) => Settlement::Absent,
            Self::Release(_) => Settlement::Released,
            Self::Forgotten(_) => Settlement::Forgotten,
            Self::Storage { deleted, .. } if deleted.is_empty() => Settlement::Forgotten,
            Self::Container { .. }
            | Self::Network(_)
            | Self::Volume
            | Self::Program { .. }
            | Self::Units
            | Self::Server(_)
            | Self::Records(_)
            | Self::Object(Some(_))
            | Self::Storage { .. }
            | Self::Claim { .. } => Settlement::Removed,
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Container { status, volumes, .. } => {
                out.write_str("remove it")?;
                status.iter().filter(|status| **status != ContainerStateStatusEnum::EMPTY).try_for_each(|status| write!(out, " ({status})"))?;
                out.write_str(" and discard its writable layer")?;
                volumes.iter().try_for_each(|volume| write!(out, " and its volume {volume}"))
            }
            Self::Network(_) => out.write_str("remove it"),
            Self::Volume => out.write_str("delete it with everything on it"),
            Self::Program { program, .. } => program.fmt(out),
            Self::Units => out.write_str("stop and remove what the supervisor runs for it"),
            Self::Server(server) => server.fmt(out),
            Self::Host { engine, settings } => {
                engine.fmt(out)?;
                settings.iter().try_for_each(|setting| write!(out, ". Remove this environment's {setting}"))
            }
            Self::Records(records) if records.is_empty() => out.write_str("forget it, as nothing written here is left in its zone"),
            Self::Records(records) => write!(out, "withdraw {}", records.iter().map(RecordSet::key).format(", ")),
            Self::Object(Some(object)) => write!(out, "delete {object}"),
            Self::Object(None) => out.write_str("forget it, as its provider holds none"),
            Self::Release(object) => write!(out, "release {object}, whose adoption failed, and delete nothing"),
            Self::Storage { deleted, forgotten, data, .. } => {
                let deletions = deleted.values().flat_map(Volumes::iter).map(|volume| match volume.directory() {
                    Some((disk, directory)) => format!("delete volume {} holding {} and its directory {directory} on {disk}", volume.name(), volume.owner()),
                    None => format!("delete volume {} holding {volume}", volume.name()),
                });
                let left = forgotten.iter().map(|volume| format!("forget volume {} holding {volume} and leave its files on the machine", volume.name()));
                write!(out, "{}", deletions.chain(left).format(", "))?;
                data.iter().try_for_each(|owner| write!(out, ", including {owner}"))
            }
            Self::Claim { cluster, name, .. } => write!(out, "delete claim {name} in {cluster}, and its data unless its storage class keeps it"),
            Self::Forgotten(cause) => write!(out, "forget it, {cause}"),
        }
    }
}

// --- [OUTCOMES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[display("currently declared")]
    Declared,
    #[display("it holds the data of {}, which stays until `destroy --delete` names it", _0.iter().format(", "))]
    Data(BTreeSet<Address>),
    #[display("owned by a development session")]
    Session,
    #[display("a rollback or an unfinished release needs it")]
    Recovery,
    #[display("{} still uses it", _0.iter().format(", "))]
    Attached(BTreeSet<String>),
    #[display("its archives stay in {store} under `{prefix}`, and nothing expires them now. `backup list` and `backup remove` reach them only while the environment is declared")]
    Archived { store: Box<str>, prefix: Box<str> },
    #[display("{_0} is protected. Declare it with `protect` set to `false` and apply that before it can go")]
    Protected(Address),
    #[display("{object} is in use by {}. Run this command again once those uses have ended", users.iter().format(", "))]
    Granted { object: Box<Address>, users: BTreeSet<EnvironmentAddress> },
    #[display("{_0} {_1}")]
    Restoring(Box<Address>, Retention),
    #[display("its provider no longer has its server. Drop it from `machines`, and list a server this environment created in `retireMachines` for `destroy` to forget it")]
    Vanished,
    #[display("the definition dropped it, and the next `apply` starts {} on another machine", _0.iter().format(", "))]
    Moving(BTreeSet<Address>),
    #[display("{_0}")]
    Blocked(String),
    #[display("{_0}")]
    Unnamed(String),
    #[display("{_0}")]
    Stated(String),
}

impl Error for Reason {}

impl Classified for Reason {
    fn class(&self) -> FailureClass { FailureClass::Refused }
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

impl Settlement {
    pub(super) fn unavailable(error: impl fmt::Display) -> Self { Self::Unavailable(error.to_string()) }
}

impl From<Reason> for Settlement {
    fn from(reason: Reason) -> Self { Self::Kept(reason) }
}

impl From<DeploymentError> for Settlement {
    fn from(error: DeploymentError) -> Self { error.only::<Reason>().cloned().map_or_else(|| Self::unavailable(&error), Self::Kept) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Outcome {
    pub target: Target,
    pub settlement: Settlement,
}

impl Outcome {
    pub(super) fn kept(target: impl Into<Target>, reason: Reason) -> Self { Self { target: target.into(), settlement: Settlement::Kept(reason) } }

    pub(super) const fn blocks_retirement(&self) -> bool { matches!(self.settlement, Settlement::Unavailable(_) | Settlement::Kept(Reason::Blocked(_) | Reason::Attached(_) | Reason::Moving(_))) }

    pub(super) const fn is_unresolved(&self) -> bool { matches!(self.settlement, Settlement::Unavailable(_) | Settlement::Kept(Reason::Blocked(_) | Reason::Attached(_) | Reason::Unnamed(_))) }

    pub(super) fn blocks_provider(&self, retiring: &BTreeMap<Address, &Retirement>) -> bool {
        let is_retiring = self.target.resource().is_some_and(|address| retiring.contains_key(address));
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
