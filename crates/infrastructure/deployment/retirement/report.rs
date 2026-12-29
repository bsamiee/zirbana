use core::error::Error;
use core::fmt;
use std::collections::BTreeSet;
use std::error::Report;

use bollard::models::ContainerStateStatusEnum;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::machine::StorageDisposition;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::{Provider, Recorded};
use zirbana_compute::machines::{DiskRetention, MachineDisk, PowerState, Removal};
use zirbana_dns::records::RecordSet;

use crate::machines::removal::Emptying;
use crate::record::{MountPoint, Retained};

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Workload,
    ServiceFrontend,
    Service,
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
    pub removal: Removal,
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
    Container {
        owner: Option<Address>,
        stage: Stage,
        #[schemars(with = "Option<String>")]
        status: Option<ContainerStateStatusEnum>,
        before: BTreeSet<String>,
        volumes: BTreeSet<String>,
    },
    Network {
        before: BTreeSet<String>,
    },
    Units,
    Machine(ProviderImpact),
    Host {
        emptying: Emptying,
        firewall: bool,
        sysctls: bool,
    },
    Records(BTreeSet<RecordSet>),
    Object(Option<String>),
    Order {
        object: Recorded,
        found: Option<String>,
        machine: Option<ProviderImpact>,
    },
    Storage {
        volumes: Vec<(MountPoint, Retained)>,
        data: BTreeSet<Address>,
    },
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
            (Self::Host { emptying, firewall, sysctls }, Self::Host { emptying: found, firewall: rules, sysctls: profile }) =>
                (!rules || *firewall) && (!profile || *sysctls) && emptying.is_confirmed(found),
            (Self::Object(_), Self::Object(None)) => true,
            (Self::Order { object: reviewed, found: expected, machine: planned }, Self::Order { object, found, machine }) =>
                reviewed == object
                    && (found.is_none() || found == expected)
                    && match (planned, machine) {
                        (Some(planned), Some(machine)) => planned.confirms(machine),
                        (None, None) => true,
                        _ => false,
                    },
            (Self::Network { before }, Self::Network { before: left }) => left.is_subset(before),
            (Self::Storage { volumes, data }, Self::Storage { volumes: held, data: left }) => volumes == held && left.is_subset(data),
            (Self::Container { owner, stage, status, before, volumes }, Self::Container { owner: held, stage: level, status: now, before: left, volumes: stored }) =>
                owner == held && stage == level && (status == now || *now != Some(ContainerStateStatusEnum::RUNNING)) && left.is_subset(before) && stored.is_subset(volumes),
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
    #[display("{}", _0.as_ref().map_or_else(|| "no record names an owner of its data".to_owned(), |owner| format!("it holds what {owner} stored. Name {owner} with `--delete`")))]
    Stored(Option<String>),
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
    #[display("{}", super::protected(_0))]
    Protected(Address),
    #[display("its provider no longer has its server. Drop it from `machines`, and list a server this environment created in `retireMachines` for `destroy` to forget it")]
    Vanished,
    #[display("the definition dropped it, so nothing on it was read. Declare it again to remove what still runs there")]
    Undeclared,
    #[display("the definition dropped it while it holds {}. Declare it again to move or delete them, or forget its data with `destroy --delete`", _0.iter().format(", "))]
    Holding(BTreeSet<Address>),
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
            Settlement::Emptied => write!(out, "emptied {target}, whose server runs on"),
            Settlement::Kept(reason) => write!(out, "kept {target}: {reason}"),
            Settlement::Unavailable(error) => write!(out, "{target}: {error}"),
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Container { status, volumes, .. } => {
                let status = status.filter(|status| *status != ContainerStateStatusEnum::EMPTY);
                out.write_str("remove it")?;
                status.iter().try_for_each(|status| write!(out, " ({status})"))?;
                out.write_str(" and discard its writable layer")?;
                volumes.iter().try_for_each(|volume| write!(out, " and its volume {volume}"))
            }
            Self::Network { .. } => out.write_str("remove it"),
            Self::Units => out.write_str("stop and remove what the supervisor runs for it"),
            Self::Machine(ProviderImpact { provider, id, allocation: None, .. }) => write!(out, "forget {provider} server {id}, which its provider no longer holds"),
            Self::Machine(ProviderImpact { provider, id, allocation: Some(Allocation { removal: Removal::TermEnd, .. }), .. }) =>
                write!(out, "turn off the renewal of {provider} server {id}. It runs until its paid term ends, and its disk goes with it"),
            Self::Machine(ProviderImpact { provider, id, allocation: Some(held), .. }) => {
                let removal = if held.removal == Removal::Running || held.power == PowerState::Stopped { "delete" } else { "stop and delete" };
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
            Self::Host { emptying, firewall, sysctls } => {
                emptying.fmt(out)?;
                let mut changes = firewall.then_some("firewall rules").into_iter().chain(sysctls.then_some("kernel settings at boot"));
                changes.try_for_each(|field| write!(out, ". Remove this environment's {field}"))
            }
            Self::Records(records) if records.is_empty() => out.write_str("forget it, as its zone holds no record of it"),
            Self::Records(records) => write!(out, "withdraw {}", records.iter().map(RecordSet::key).format(", ")),
            Self::Object(Some(object)) => write!(out, "delete {object}"),
            Self::Order { object, found, machine } => {
                match (machine, found) {
                    (Some(machine), _) => write!(out, "{}", Self::Machine(machine.clone()))?,
                    (None, Some(found)) => write!(out, "delete {found} of the failed order")?,
                    (None, None) => write!(out, "forget {}, which its provider no longer holds", object.identity.id)?,
                }
                object.scope.iter().try_for_each(|scope| write!(out, " at {}", scope.provider))?;
                object.account.iter().try_for_each(|account| write!(out, " in account {account}"))
            }
            Self::Storage { volumes, data } => {
                let actions = volumes.iter().format_with(", ", |(point, held), emit| match (&held.backing, &point.replica.machine) {
                    (Some(backing), _) => emit(&format_args!("delete volume {} holding {point} and its directory {} on {}", held.volume, backing.directory, backing.disk)),
                    (None, Some(_)) => emit(&format_args!("delete volume {} holding {point}", held.volume)),
                    (None, None) => emit(&format_args!("forget volume {} holding {point} and leave its files on the machine", held.volume)),
                });
                write!(out, "{actions}")?;
                data.iter().try_for_each(|owner| write!(out, ", including {owner}"))
            }
            Self::Abandoned(machine) => write!(out, "forget it, as {machine} left the definition. What is on that server stays there"),
            Self::Object(None) => out.write_str("forget it, as its provider holds none"),
        }
    }
}
