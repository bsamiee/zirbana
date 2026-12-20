use core::fmt;
use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_document::environment::Move;
use zirbana_document::names::Name;
use zirbana_document::provider::Form;

use crate::scheduling::{Resource, Workload};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum PlacementConflict {
    #[display("{workload} requires {copies} copies, assigned {assigned}")]
    Count { workload: Workload, copies: usize, assigned: usize },
    #[display("{workload} cannot use {machine}: its availability is unobserved")]
    Unobserved { workload: Workload, machine: Name },
    #[display("{workload} cannot use {machine}: the machine is unavailable")]
    Unavailable { workload: Workload, machine: Name },
    #[display("{workload} cannot use {machine}: its runtime is incompatible")]
    Incompatible { workload: Workload, machine: Name },
    #[display("{workload} cannot use {machine}: its retained data is on {retained}")]
    Retained { workload: Workload, machine: Name, retained: Name },
    #[display("{workload} cannot move from {retained} to {machine}: the declared {method} transfer is unavailable")]
    Transfer { workload: Workload, machine: Name, retained: Name, method: Move },
    #[display("instance:{instance} cannot move retained data from {machine} to {vendor} without a supported transfer")]
    HostedTransfer { instance: Name, machine: Name, vendor: Box<Form> },
    #[display("{workload} cannot reach {dependency} from {machine}")]
    Unreachable { workload: Workload, machine: Name, dependency: Workload },
    #[display("{workload} cannot reach ingress on {ingress} from {machine}")]
    Ingress { workload: Workload, machine: Name, ingress: Name },
    #[display("{machine} needs {}", capacity(*resource, *required, *observed))]
    Capacity { machine: Name, resource: Resource, required: u128, observed: Option<u64> },
    #[display("{machine} cannot publish TCP port {port} for {}", workloads.iter().format(", "))]
    Port { machine: Name, port: NonZero<u16>, workloads: NEVec<Workload> },
    #[display("{machine} has no observed Docker filesystem capacity after bootstrap")]
    PendingDisk { machine: Name },
    #[display("quota {name} in {scope} requires {required}, with {remaining} remaining")]
    Quota { scope: String, name: String, required: u128, remaining: u64 },
}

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

impl PlacementConflict {
    #[must_use]
    pub const fn machine(&self) -> Option<&Name> {
        match self {
            Self::Count { .. } | Self::Quota { .. } => None,
            Self::Unobserved { machine, .. }
            | Self::Unavailable { machine, .. }
            | Self::Incompatible { machine, .. }
            | Self::Retained { machine, .. }
            | Self::Transfer { machine, .. }
            | Self::HostedTransfer { machine, .. }
            | Self::Unreachable { machine, .. }
            | Self::Ingress { machine, .. }
            | Self::Capacity { machine, .. }
            | Self::Port { machine, .. }
            | Self::PendingDisk { machine } => Some(machine),
        }
    }
}
