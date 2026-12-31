#![feature(
    adt_const_params,
    array_try_map,
    auto_traits,
    default_field_values,
    deref_patterns,
    error_reporter,
    gen_blocks,
    impl_restriction,
    ip,
    macro_attr,
    macro_derive,
    macro_metavar_expr,
    map_try_insert,
    mut_restriction,
    negative_impls,
    nonpoison_mutex,
    normalize_lexically,
    once_cell_try,
    process_setsid,
    sync_nonpoison,
    type_changing_struct_update
)]
#![recursion_limit = "256"]

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod accounts;
mod application;
pub mod changes;
mod clusters;
pub mod containers;
pub mod continuity;
pub mod controller;
pub mod definition;
pub mod development;
mod errors;
mod grants;
pub mod host;
pub mod images;
pub mod inspection;
pub mod machines;
mod network;
pub mod observation;
mod operator;
pub mod plan;
pub mod releases;
pub mod requests;
pub mod retirement;
pub mod rotation;
mod services;
pub mod state;
mod suppliers;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::class::{Classified, FailureClass};
pub use errors::failure::{Failure, RemovalSelection, RunHandle, SuggestedArguments, SuggestedCall, SuggestedPlace, SuggestedRemoval, SuggestedRun};
pub use errors::{Cancel, Cause, DeploymentError, Ended, Regroup, Stale, during};
pub use grants::imports::{Absence, ImportReport};
pub use network::certificates::Alias;
pub use network::certificates::renewals::RenewalWindow;
pub use network::connectivity::callers::CallerPath;
pub use network::observation::Network;
pub use operator::{Context, Operator};
