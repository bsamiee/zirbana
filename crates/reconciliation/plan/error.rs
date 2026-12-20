use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_document::category::Category;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Id, Kind, Owner, ProcessReference};
use zirbana_document::names::Name;

use core::num::NonZero;

use crate::connection::InstancePort;
use crate::scheduling::{Resource, Workload};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("the store keeps no loopback port for {}", ports.iter().format(", "))]
    Unported { ports: NEVec<InstancePort> },
    #[error("no service instance satisfies `{owner}`")]
    Unbound { owner: Owner },
    #[error("the store holds no record of instance `{instance}`")]
    Unrecorded { instance: Name },
    #[error("the store's record of instance `{instance}` holds no login of `{spelling}`")]
    Unlogged { instance: Name, spelling: String },
    #[error("instance `{instance}` gives no value of a `{category}` on this computer")]
    Unvalued { instance: Name, category: Category },
    #[error("queue `{queue}` has no home among the instances this computer runs")]
    Unhomed { queue: Owner },
    #[error("{0} has no serving port")]
    ProcessPort(ProcessReference),
    #[error("connection URL: {0}")]
    Endpoint(#[source] url::ParseError),
    #[error("{} cannot carry login information", endpoint.ascii_serialization())]
    Credentials { endpoint: url::Origin },
}

// --- [REFUSALS] ------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error(transparent)]
    Binding(#[from] PlanError),
    #[error("placement solver: {0}")]
    Solver(#[from] microlp::Error),
    #[error("placement ended before a feasible assignment was found")]
    Interrupted,
    #[error("no joint assignment for {}", .0.iter().format(", "))]
    Infeasible(Vec<Workload>),
    #[error("a cycle of application readiness involves {0}")]
    Cycle(Id<{ Kind::App }>),
    #[error("{app} requires {target} in this placement")]
    AppDependency { app: Id<{ Kind::App }>, target: ProcessReference },
    #[error("a release task of {app} requires {target} before its own app starts")]
    TaskDependency { app: Id<{ Kind::App }>, target: ProcessReference },
    #[error("{}", .0.iter().format("\n"))]
    Conflicts(Vec<PlacementConflict>),
}

#[derive(Debug, PartialEq, Eq, derive_more::Display)]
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
    #[display("{workload} cannot reach {dependency} from {machine}")]
    Unreachable { workload: Workload, machine: Name, dependency: Workload },
    #[display("{workload} cannot reach ingress on {ingress} from {machine}")]
    Ingress { workload: Workload, machine: Name, ingress: Name },
    #[display("{machine} needs {required} {resource}, observed {}", observed.map_or_else(|| "unknown".to_owned(), |known| known.to_string()))]
    Capacity { machine: Name, resource: Resource, required: u128, observed: Option<u64> },
    #[display("{machine} cannot publish TCP port {port} for {}", workloads.iter().format(", "))]
    Port { machine: Name, port: NonZero<u16>, workloads: Vec<Workload> },
    #[display("{machine} has no observed Docker filesystem capacity after bootstrap")]
    PendingDisk { machine: Name },
}

impl PlacementConflict {
    #[must_use]
    pub const fn machine(&self) -> Option<&Name> {
        match self {
            Self::Count { .. } => None,
            Self::Unobserved { machine, .. }
            | Self::Unavailable { machine, .. }
            | Self::Incompatible { machine, .. }
            | Self::Retained { machine, .. }
            | Self::Unreachable { machine, .. }
            | Self::Ingress { machine, .. }
            | Self::Capacity { machine, .. }
            | Self::Port { machine, .. }
            | Self::PendingDisk { machine } => Some(machine),
        }
    }
}

