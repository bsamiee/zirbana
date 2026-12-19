#![feature(default_field_values, deref_patterns, type_changing_struct_update)]

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_document::{Category, Name, Owner, Refusal};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("replicas cannot be placed within the observed machine capacity: {0}")]
    Capacity(#[from] microlp::Error),
    #[error("placement ended before a feasible assignment was found")]
    Interrupted,
    #[error("placement did not preserve the requested replica count")]
    ReplicaCount,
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
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod address;
mod connection;
mod folder;
mod instances;
mod keep;
mod placement;
mod processes;
mod resolution;
mod scheduling;
mod secrets;
mod shares;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use address::StateUnit;
pub use connection::{Access, Binding, Connection, Credential, Front, InstancePort, Serving, bindings, connected, needed, outputs};
pub use folder::{EngineHome, GUEST, OWN, Own, SESSION, Subfolder, digest, kept};
pub use instances::{Hosting, Instance, InstanceIdentity, Placed, form};
pub use keep::HOUSEKEEPING_MINUTES;
pub use placement::{Placement, Routed, placed};
pub use processes::Run;
pub use resolution::{Resources, resolved};
pub use scheduling::{Limits, Schedule};
pub use secrets::{secrets, unheld};
pub use shares::{BucketPolicy, Home, Share, ShareKind, Work, spelled};
