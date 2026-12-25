use core::fmt;
use std::collections::BTreeSet;

use bollard::models::ContainerStateStatusEnum;
use serde::{Deserialize, Serialize};
use zirbana::machine::StorageDisposition;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::Provider;
use zirbana_compute::machines::PowerState;
use zirbana_dns::records::RecordSet;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Target {
    #[display("{_0}")]
    Resource(Address),
    #[display("container {name} on {machine}")]
    Container { machine: Id<{ Kind::Machine }>, name: String, id: String },
    #[display("Docker network {name} on {machine}")]
    Network { machine: Id<{ Kind::Machine }>, name: String, id: String },
    #[display("volume {name} on {machine}")]
    Volume { machine: Id<{ Kind::Machine }>, name: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Workload,
    ServiceFrontend,
    Service,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    Container { owner: Option<Address>, stage: Stage, status: Option<ContainerStateStatusEnum>, before: BTreeSet<String> },
    Network { before: BTreeSet<String> },
    Units,
    Machine(ProviderImpact),
    Records(BTreeSet<RecordSet>),
    Object(Option<String>),
}

impl Effect {
    pub(super) fn is_confirmed(&self, found: &Self) -> bool {
        match (self, found) {
            (Self::Records(reviewed), Self::Records(found)) => found.is_subset(reviewed),
            (Self::Machine(reviewed), Self::Machine(found)) => *found == ProviderImpact { power: found.power.and(reviewed.power), ..reviewed.clone() },
            (Self::Object(_), Self::Object(None)) => true,
            (reviewed, found) => reviewed == found,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    #[display("currently declared")]
    Declared,
    #[display("removing its containers keeps its data")]
    Data,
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
    #[display("protected until an apply sets `protect` to `false`")]
    Protected,
    #[display("{_0}")]
    Unnamed(String),
    #[display("{_0}")]
    Stated(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Settlement {
    Removed,
    Absent,
    Kept(Reason),
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{}", self.stated())]
pub struct Outcome {
    pub target: Target,
    pub settlement: Settlement,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Outcome {
    pub(super) const fn blocks_retirement(&self) -> bool {
        matches!(self.settlement, Settlement::Unavailable(_) | Settlement::Kept(Reason::Ingress | Reason::Transition | Reason::AutoRemove | Reason::Attached))
    }

    pub(super) const fn is_unresolved(&self) -> bool { self.blocks_retirement() || matches!(self.settlement, Settlement::Kept(Reason::Unnamed(_))) }

    pub(super) fn blocks_provider(&self, retiring: &BTreeSet<Address>) -> bool {
        let is_retiring = matches!(&self.target, Target::Resource(address @ Address { .. }) if matches!(address.segments(), [Segment::Machine(_)]) && retiring.contains(address));
        !is_retiring && self.blocks_retirement() || self.settlement == Settlement::Kept(Reason::Recovery)
    }

    fn stated(&self) -> impl fmt::Display {
        fmt::from_fn(|out| match &self.settlement {
            Settlement::Removed => write!(out, "removed {}", self.target),
            Settlement::Absent => write!(out, "{} was already absent", self.target),
            Settlement::Kept(reason) => write!(out, "kept {}: {reason}", self.target),
            Settlement::Unavailable(error) => write!(out, "{}: {error}", self.target),
        })
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Container { status, .. } => {
                let status = status.filter(|status| *status != ContainerStateStatusEnum::EMPTY);
                out.write_str("remove it")?;
                status.iter().try_for_each(|status| write!(out, " ({status})"))?;
                out.write_str(" and discard its writable layer")
            }
            Self::Network { .. } => out.write_str("remove it"),
            Self::Units => out.write_str("stop and remove what the supervisor runs for it"),
            Self::Machine(ProviderImpact { provider, id, storage, power, .. }) => {
                let storage = match storage {
                    StorageDisposition::Retain => "retain its disks",
                    StorageDisposition::Delete => "delete its disks",
                };
                write!(out, "retire {provider} instance {id} ({}) and {storage}", power.map_or_else(|| "absent".to_owned(), |power| power.to_string()))
            }
            Self::Records(records) => write!(out, "withdraw {} DNS record sets", records.len()),
            Self::Object(Some(object)) => write!(out, "delete {object}"),
            Self::Object(None) => out.write_str("forget it, as its provider holds none"),
        }
    }
}
