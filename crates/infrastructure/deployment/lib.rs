#![feature(
    adt_const_params,
    array_try_map,
    auto_traits,
    default_field_values,
    deref_patterns,
    error_reporter,
    ip,
    map_try_insert,
    negative_impls,
    nonpoison_mutex,
    normalize_lexically,
    once_cell_try,
    process_setsid,
    sync_nonpoison,
    type_changing_struct_update
)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod accounts;
mod application;
pub mod changes;
pub mod containers;
pub mod continuity;
pub mod controller;
pub mod definition;
pub mod development;
mod errors;
mod grants;
pub mod host;
pub mod inspection;
pub mod machines;
pub mod network;
pub mod observation;
mod operator;
pub mod plan;
pub mod releases;
pub mod requests;
pub mod retirement;
pub mod rotation;
mod services;
pub mod state;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use application::process::Launch;
pub use errors::class::FailureClass;
pub use errors::{Annotated, Cancel, DeploymentError, Exchange, RecordError};
pub use grants::Permit;
pub use grants::imports::{Absence, ImportReport, MissingImport};
