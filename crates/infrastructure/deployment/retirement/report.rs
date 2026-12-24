use core::fmt;
use std::collections::BTreeSet;

use bollard::models::ContainerStateStatusEnum;
use serde::{Deserialize, Serialize};
use zirbana::machine::StorageDisposition;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::Provider;
use zirbana_compute::machines::PowerState;
use zirbana_dns::records::RecordSet;


#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Target {
    #[display("{_0}")]
    Resource(Address),
    #[display("daemons on {_0}")]
    Daemons(Id<{ Kind::Machine }>),
    #[display("container {id} on {machine}")]
    Container { machine: Id<{ Kind::Machine }>, id: String },
    #[display("Docker network {id} on {machine}")]
    Network { machine: Id<{ Kind::Machine }>, id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderImpact {
    pub provider: Provider,
    pub id: String,
    pub immutable_id: String,
    pub storage: StorageDisposition,
    pub volumes: BTreeSet<Name>,
    pub power: Option<PowerState>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    pub asset: Asset,
    pub stage: Stage,
    pub activity: Option<ContainerStateStatusEnum>,
    pub dependencies: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Kept {
    pub asset: Asset,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[display("currently declared")]
    Declared,
    #[display("owned by a development session")]
    Session,
    #[display("an ingress controller owns its traffic")]
    Ingress,
    #[display("the ingress controller has its own lifecycle")]
    IngressOwner,
    #[display("a rollback or an unfinished release needs it")]
    Recovery,
    #[display("replacement or native ownership is incomplete")]
    Transition,
    #[display("Docker would remove its volumes on exit")]
    AutoRemove,
    #[display("an endpoint still uses it")]
    Attached,
}

impl Kept {
    pub(super) const fn blocks_retirement(&self) -> bool { matches!(self.reason, Reason::Ingress | Reason::Transition | Reason::AutoRemove | Reason::Attached) }

    pub(super) const fn blocks_service_retirement(&self) -> bool { self.blocks_retirement() || matches!(self.reason, Reason::Recovery) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Workload,
    ServiceFrontend,
    Service,
    Network,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Docker(Removal),
    Machine(ProviderImpact),
    Supervisor,
    Dns { records: BTreeSet<RecordSet> },
    Resource { resource: Option<String> },
}

impl Effect {
    pub(super) const fn rank(&self) -> (u8, Option<Stage>) {
        match self {
            Self::Dns { .. } => (0, None),
            Self::Supervisor => (1, None),
            Self::Docker(step) => (2, Some(step.stage)),
            Self::Machine(_) => (3, None),
            Self::Resource { .. } => (4, None),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Retained {
    Machine,
    Volume(String),
    Workload(Kept),
}

#[derive(Debug, Clone, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Location {
    #[display("{_0}")]
    Machine(Name),
    #[display("{_0}")]
    Native(Target),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Removed(Target),
    Absent(Target),
    Retained { machine: Name, resource: Retained },
    Kept { target: Target, reason: String },
    Unavailable { location: Location, error: String },
}

impl Outcome {
    pub(super) const fn blocks_retirement(&self) -> bool {
        match self {
            Self::Unavailable { .. } => true,
            Self::Retained { resource: Retained::Workload(kept), .. } => kept.blocks_retirement(),
            _ => false,
        }
    }

    pub(super) fn blocks_provider(&self, excluded: &BTreeSet<&Name>) -> bool {
        match self {
            Self::Unavailable { location: Location::Machine(machine), .. } => !excluded.contains(machine),
            Self::Unavailable { .. } => true,
            Self::Retained { resource: Retained::Workload(kept), .. } => kept.blocks_service_retirement(),
            _ => false,
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Docker(step) => match (step.stage, step.activity) {
                (Stage::Network, _) => write!(out, "remove network {}", step.asset.name),
                (_, Some(activity)) if activity != ContainerStateStatusEnum::EMPTY => write!(out, "remove {} ({activity}) and discard its writable layer", step.asset.name),
                _ => write!(out, "remove {} and discard its writable layer", step.asset.name),
            },
            Self::Machine(impact) => {
                let storage = match impact.storage {
                    StorageDisposition::Retain => "retain its disks",
                    StorageDisposition::Delete => "delete its disks",
                };
                let power = impact.power.map_or_else(|| "absent".to_owned(), |power| power.to_string());
                write!(out, "retire {} instance {} ({power}) and {storage}", impact.provider, impact.id)
            }
            Self::Dns { records } => write!(out, "withdraw {} DNS record sets", records.len()),
            Self::Supervisor => out.write_str("stop and remove them"),
            Self::Resource { resource: Some(resource) } => write!(out, "delete {resource}"),
            Self::Resource { resource: None } => out.write_str("forget it, as its provider holds none"),
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Removed(target) => write!(out, "removed {target}"),
            Self::Absent(target) => write!(out, "{target} was already absent"),
            Self::Unavailable { location, error } => write!(out, "{location}: {error}"),
            Self::Kept { target, reason } => write!(out, "kept {target}: {reason}"),
            Self::Retained { machine, resource } => match resource {
                Retained::Machine => write!(out, "retained machine {machine}"),
                Retained::Volume(volume) => write!(out, "{machine} retained volume {volume}"),
                Retained::Workload(kept) => write!(out, "{machine} retained {} ({})", kept.asset.name, kept.reason),
            },
        }
    }
}
