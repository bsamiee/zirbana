#![feature(default_field_values, deref_patterns, type_changing_struct_update)]

use core::num::NonZero;

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use zirbana_document::{Category, Name, Owner, Refusal};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error(
        "the store keeps no loopback port for {}",
        ports.iter().format_with(", ", |(container, port), line| line(&format_args!("port {port} of `{container}`")))
    )]
    Unported { ports: NEVec<(Name, NonZero<u16>)> },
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
mod secrets;
mod shares;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use address::StateUnit;
pub use connection::{Connection, Credential, Front, Serving, connected, needed, outputs};
pub use folder::{EngineHome, GUEST, OWN, Own, SESSION, Subfolder, digest, kept};
pub use instances::{Hosting, Instance, Placed, form};
pub use keep::HOUSEKEEPING_MINUTES;
pub use placement::{Placement, Routed, placed};
pub use processes::Run;
pub use resolution::{Keep, Resources, resolved};
pub use secrets::{secrets, unheld};
pub use shares::{Home, Share, ShareKind, Work, spelled};
