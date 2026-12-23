use core::fmt;
use core::num::NonZero;

use itertools::Itertools;
use microlp::{Stats, TerminationReason};
use nonempty_collections::NEVec;
use zirbana::errors::{InvalidValue, Refusal, Subject};
use zirbana::names::Name;
use zirbana::reference::{Kind, Owner};

use crate::scheduling::{Resource, Workload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no service instance satisfies `{owner}`")]
    Unbound { owner: Owner },
    #[error("{subject} {reason}")]
    Unconnected { subject: Box<Subject>, reason: String },
    #[error("{}", .0.iter().format("\n"))]
    Conflicts(NEVec<PlacementConflict>),
    #[error("placement ended before a feasible assignment was found ({reason:?}, {} nodes)", stats.nodes_solved)]
    Interrupted { reason: TerminationReason, stats: Stats },
    #[error("placement solver: {0}")]
    Solver(#[from] microlp::Error),
}

impl From<InvalidValue> for PlanError {
    fn from(value: InvalidValue) -> Self { Self::Refused(NEVec::new(value.into())) }
}

impl PlanError {
    pub(crate) fn unconnected(subject: Subject, reason: impl Into<String>) -> Self { Self::Unconnected { subject: Box::new(subject), reason: reason.into() } }

    #[must_use]
    pub fn unrecorded(instance: &Name) -> Self { Self::unconnected(service(instance), "has no endpoint record") }

    #[must_use]
    pub fn unpublished(instance: &Name, ports: &[NonZero<u16>]) -> Self { Self::unconnected(service(instance), format!("publishes no port {}", ports.iter().format(", "))) }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum PlacementConflict {
    #[display("{workload} requires {copies} copies, assigned {assigned}")]
    Count { workload: Workload, copies: usize, assigned: usize },
    #[display("{workload} cannot use {machine}: {reason}")]
    Unsuitable { workload: Workload, machine: Name, reason: String },
    #[display("{workload} cannot reach {destination} from {machine}")]
    Unreachable { workload: Workload, machine: Name, destination: String },
    #[display("{machine} needs {}", capacity(*resource, *required, *observed))]
    Capacity { machine: Name, resource: Resource, required: u128, observed: Option<u64> },
    #[display("{machine} cannot publish TCP port {port} for {}", workloads.iter().format(", "))]
    Port { machine: Name, port: NonZero<u16>, workloads: NEVec<Workload> },
    #[display("quota {name} in {scope} requires {required}, with {remaining} remaining")]
    Quota { scope: String, name: String, required: u128, remaining: u64 },
    #[display("no joint assignment for {}", _0.iter().format(", "))]
    Joint(NEVec<Workload>),
}

impl PlacementConflict {
    #[must_use]
    pub const fn machine(&self) -> Option<&Name> {
        match self {
            Self::Count { .. } | Self::Quota { .. } | Self::Joint(_) => None,
            Self::Unsuitable { machine, .. } | Self::Unreachable { machine, .. } | Self::Capacity { machine, .. } | Self::Port { machine, .. } => Some(machine),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn service(instance: &Name) -> Subject { Subject::Thing { kind: Kind::Instance, name: instance.clone() } }

pub(crate) fn conflicts(faults: impl IntoIterator<Item = PlacementConflict>) -> Result<(), PlanError> {
    NEVec::try_from_vec(faults.into_iter().collect()).map_or(Ok(()), |faults| Err(PlanError::Conflicts(faults)))
}

pub(crate) fn refused(refusals: Vec<Refusal>) -> Result<(), PlanError> { NEVec::try_from_vec(refusals).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals))) }

fn capacity(resource: Resource, required: u128, observed: Option<u64>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let unit = match resource {
            Resource::Memory | Resource::Disk => {
                let display = |amount| bytesize::ByteSize::b(amount).display().iec().to_string();
                if let Ok(needed) = u64::try_from(required) {
                    let need = display(needed);
                    match observed.map(display) {
                        None => return write!(out, "{need} of {resource}, observed unknown"),
                        Some(have) if need != have || observed == Some(needed) => return write!(out, "{need} of {resource}, observed {have} of {resource}"),
                        Some(_) => {}
                    }
                }
                " bytes of"
            }
            Resource::Cpu | Resource::Gpu => "",
        };
        write!(out, "{required}{unit} {resource}, observed ")?;
        match observed {
            Some(value) => write!(out, "{value}{unit} {resource}"),
            None => out.write_str("unknown"),
        }
    })
}
