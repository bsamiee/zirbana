use core::error::Error;
use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::ContainerStateStatusEnum;
use itertools::{Itertools, chain, iproduct};
use serde::{Deserialize, Serialize};
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind};
use zirbana_accounts::Provider;
use zirbana_compute::machines::{DiskRetention, Lifecycle, MachineDisk, PowerState};
use zirbana_dns::records::RecordSet;
use zirbana_state::records::Fingerprint;

use super::{Difference, RemovalError};
use crate::DeploymentError;
use crate::continuity::recovery::Retention;
use crate::machines::removal::Uninstall;
use crate::state::volumes::Volumes;
use crate::state::work::steps::StepKind;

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
}

// --- [REMOVALS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Removals {
    pub docker: Vec<DockerRemoval>,
    pub programs: Vec<ProgramRemoval>,
    pub resources: BTreeMap<Address, Effect>,
}

impl Removals {
    pub(super) fn steps(&self) -> impl Iterator<Item = (Target, Address)> {
        chain!(
            self.docker.iter().map(|removal| (removal.target(), removal.step())),
            self.programs.iter().map(|removal| (removal.target(), removal.step())),
            self.resources.keys().map(|address| (address.clone().into(), address.clone())),
        )
    }

    pub(super) fn targets(&self) -> BTreeSet<Target> { self.steps().map(|(target, _)| target).collect() }

    pub(super) fn difference(&self, current: &Self) -> Option<Difference> {
        let resources = self.resources.iter().filter_map(|(address, reviewed)| Some((reviewed, current.resources.get(address)?)));
        let replaced = resources.clone().flat_map(|(reviewed, current)| reviewed.replaced_volumes(current)).collect::<BTreeSet<_>>();
        let is_confirmed = resources.clone().all(|(reviewed, current)| reviewed.is_confirmed(current))
            && iproduct!(&self.docker, &current.docker).all(|(reviewed, current)| reviewed.id != current.id || reviewed.is_confirmed(current))
            && iproduct!(&self.programs, &current.programs).all(|(reviewed, current)| reviewed.target() != current.target() || reviewed.is_confirmed(current));
        match (replaced.is_empty(), is_confirmed) {
            (false, _) => Some(Difference::Volume(replaced)),
            (true, false) => Some(Difference::Observed),
            (true, true) => None,
        }
    }
}

impl fmt::Display for Removals {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.docker.iter().try_for_each(|removal| writeln!(out, "  {removal}"))?;
        self.programs.iter().try_for_each(|removal| writeln!(out, "  {}: {}", removal.target(), removal.program))?;
        self.resources.iter().try_for_each(|(address, effect)| writeln!(out, "  {address}: {effect}"))
    }
}

// --- [DOCKER]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Workload,
    ServiceFrontend,
    Service,
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DockerRemoval {
    pub machine: Id<{ Kind::Machine }>,
    pub name: String,
    pub id: String,
    pub stage: Stage,
    #[schemars(description = "Containers that end first, as they use this container or network")]
    pub before: BTreeSet<String>,
    pub owner: Option<Address> = None,
    #[schemars(with = "Option<String>")]
    pub status: Option<ContainerStateStatusEnum> = None,
    pub volumes: BTreeSet<String> = BTreeSet::new(),
}

impl DockerRemoval {
    pub(super) fn target(&self) -> Target {
        let (machine, name, id) = (self.machine.clone(), self.name.clone(), self.id.clone());
        match self.stage {
            Stage::Workload | Stage::ServiceFrontend | Stage::Service => Target::Container { machine, name, id },
            Stage::Network => Target::Network { machine, name, id },
        }
    }

    pub(super) fn step(&self) -> Address {
        Address::from(match self.stage {
            Stage::Workload => StepKind::MachineRelease(self.machine.name()),
            Stage::ServiceFrontend | Stage::Service => StepKind::Services(self.machine.name()),
            Stage::Network => StepKind::Runtime(self.machine.name()),
        })
    }

    fn is_confirmed(&self, current: &Self) -> bool {
        self.owner == current.owner
            && self.stage == current.stage
            && (self.status == current.status || current.status != Some(ContainerStateStatusEnum::RUNNING))
            && current.before.is_subset(&self.before)
            && current.volumes.is_subset(&self.volumes)
    }
}

impl fmt::Display for DockerRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}: remove it", self.target())?;
        self.status.iter().filter(|status| **status != ContainerStateStatusEnum::EMPTY).try_for_each(|status| write!(out, " ({status})"))?;
        if self.stage != Stage::Network {
            out.write_str(" and discard its writable layer")?;
        }
        self.volumes.iter().try_for_each(|volume| write!(out, " and its volume {volume}"))
    }
}

// --- [PROGRAMS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProgramRemoval {
    pub cluster: Id<{ Kind::Cluster }>,
    pub name: String,
    pub owner: Option<Address>,
    pub program: Program,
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

impl ProgramRemoval {
    pub(super) fn target(&self) -> Target { Target::Program { cluster: self.cluster.clone(), name: self.name.clone() } }

    pub(super) fn step(&self) -> Address { StepKind::ClusterRelease(self.cluster.name()).into() }

    fn is_confirmed(&self, current: &Self) -> bool {
        self.owner == current.owner
            && match (&self.program, &current.program) {
                (Program::Version { .. }, Program::Version { .. }) => true,
                (Program::Task { uid, .. }, Program::Task { uid: current, .. }) => uid == current,
                (Program::Version { .. } | Program::Task { .. }, _) => false,
            }
    }
}

// --- [RESOURCES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Units,
    Server(ServerRemoval),
    Host { engine: Uninstall, settings: BTreeSet<HostSetting> },
    Records(BTreeSet<RecordSet>),
    Object(Option<String>),
    Release(String),
    Storage { deleted: BTreeMap<Name, Volumes>, forgotten: Volumes, data: BTreeSet<Address>, identities: BTreeSet<(String, Fingerprint)> },
    Claim { cluster: Id<{ Kind::Cluster }>, name: String, uid: String },
    Forgotten(Forgotten),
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
    pub(super) fn is_recorded(&self, step: &Address) -> bool {
        match self {
            Self::Units | Self::Host { .. } => false,
            Self::Forgotten(Forgotten::Machine(machine)) => machine != step,
            Self::Server(_) | Self::Records(_) | Self::Object(_) | Self::Release(_) | Self::Storage { .. } | Self::Claim { .. } | Self::Forgotten(Forgotten::Namespace | Forgotten::Cluster(_)) => true,
        }
    }

    pub(super) fn is_confirmed(&self, current: &Self) -> bool {
        match (self, current) {
            (Self::Server(reviewed), Self::Server(current)) => reviewed.is_confirmed(current),
            (Self::Host { engine, settings }, Self::Host { engine: current, settings: left }) => left.is_subset(settings) && engine.is_confirmed(current),
            (Self::Records(reviewed), Self::Records(current)) => current.is_subset(reviewed),
            (Self::Server(_) | Self::Object(_) | Self::Forgotten(Forgotten::Namespace | Forgotten::Cluster(_)), Self::Object(None)) => true,
            (Self::Storage { deleted, forgotten, data, identities }, Self::Storage { deleted: removed, forgotten: lost, data: left, identities: current }) =>
                (deleted, forgotten) == (removed, lost) && left.is_subset(data) && current.is_subset(identities),
            (reviewed, current) => reviewed == current,
        }
    }

    fn replaced_volumes(&self, current: &Self) -> BTreeSet<String> {
        if let (Self::Storage { identities, .. }, Self::Storage { identities: current, .. }) = (self, current) {
            (current - identities).into_iter().map(|(name, _)| name).collect()
        } else {
            BTreeSet::new()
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
            Self::Units | Self::Server(_) | Self::Records(_) | Self::Object(Some(_)) | Self::Storage { .. } | Self::Claim { .. } => Settlement::Removed,
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
    #[display("{_0} is protected. Declare it with `protect` set to `false` and apply that before it can go")]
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

impl From<Reason> for DeploymentError {
    fn from(reason: Reason) -> Self { RemovalError::Kept(Box::new(reason)).into() }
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
    pub(super) fn unavailable(error: impl Error) -> Self { Self::Unavailable(Report::new(error).to_string()) }

    const fn blocks_retirement(&self) -> bool {
        matches!(
            self,
            Self::Unavailable(_)
                | Self::Kept(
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
}

impl From<DeploymentError> for Settlement {
    fn from(error: DeploymentError) -> Self {
        match error.into_source() {
            Ok(RemovalError::Kept(reason)) => Self::Kept(*reason),
            Ok(refusal) => Self::unavailable(refusal),
            Err(error) => Self::unavailable(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Outcome {
    pub target: Target,
    pub settlement: Settlement,
}

impl Outcome {
    pub(super) fn kept(target: impl Into<Target>, reason: Reason) -> Self { Self { target: target.into(), settlement: Settlement::Kept(reason) } }

    pub(super) const fn blocks_retirement(&self) -> bool { self.settlement.blocks_retirement() }

    pub(super) const fn is_unresolved(&self) -> bool {
        matches!(self.settlement, Settlement::Kept(Reason::Unnamed(_))) || self.blocks_retirement() && !matches!(self.settlement, Settlement::Kept(Reason::Moving(_)))
    }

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
