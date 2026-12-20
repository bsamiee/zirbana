#![feature(default_field_values, ip, type_changing_struct_update)]

pub mod connection;
pub mod error;
mod keep;
pub mod network;
pub mod placement;
pub mod resources;
pub mod scheduling;
pub mod secrets;
pub mod services;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_document::catalog::{InstancePort, Property};
use zirbana_document::category::Category;
use zirbana_document::error::Refusal;
use zirbana_document::identity::{Owner, ProcessReference};
use zirbana_document::names::Name;

use crate::error::PlacementConflict;
use crate::scheduling::{DependencyError, SolveError};
use crate::services::PostgresInstallationError;

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no published port for {}", ports.iter().format(", "))]
    Unported { ports: NEVec<InstancePort> },
    #[error("no service instance satisfies `{owner}`")]
    Unbound { owner: Owner },
    #[error("no endpoint record for instance `{instance}`")]
    Unrecorded { instance: Name },
    #[error("instance `{instance}` has no credential for `{spelling}`")]
    Unlogged { instance: Name, spelling: String },
    #[error("instance `{instance}` gives no connection value for `{category}`")]
    Unvalued { instance: Name, category: Category },
    #[error("queue `{queue}` has no home database in this plan")]
    Unhomed { queue: Owner },
    #[error("instance `{instance}` requires a proxy on this network")]
    Proxy { instance: Name },
    #[error("instance `{instance}` ({category}) supplies no {property} value")]
    Property { instance: Name, category: Category, property: Property },
    #[error("no reachable endpoint for {0}")]
    ProcessEndpoint(ProcessReference),
    #[error("{0} requires an entry command")]
    Entry(ProcessReference),
    #[error("{0} has no serving port")]
    ProcessPort(ProcessReference),
    #[error("connection URL: {0}")]
    Endpoint(#[source] url::ParseError),
    #[error("{} cannot carry login information", endpoint.ascii_serialization())]
    Credentials { endpoint: url::Origin },
    #[error(transparent)]
    Solve(#[from] SolveError),
    #[error("{}", _0.iter().format("\n"))]
    Dependencies(NEVec<DependencyError>),
    #[error("{}", _0.iter().format("\n"))]
    Installations(NEVec<PostgresInstallationError>),
    #[error("{}", .0.iter().format("\n"))]
    Conflicts(NEVec<PlacementConflict>),
    #[error("{}", .0.iter().format("\n"))]
    Components(NEVec<SolveError>),
}
