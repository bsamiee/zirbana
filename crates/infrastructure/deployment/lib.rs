#![feature(
    adt_const_params,
    array_try_map,
    default_field_values,
    deref_patterns,
    error_reporter,
    exit_status_error,
    nonpoison_mutex,
    once_cell_try,
    sync_nonpoison,
    try_blocks,
    type_changing_struct_update
)]

mod access;
pub mod accounts;
mod application;
mod apply;
mod changes;
pub mod configuration;
pub mod containers;
pub mod continuity;
mod definition;
pub mod delivery;
pub mod development;
mod errors;
pub mod host;
mod hosted;
pub mod ingress;
pub mod inspection;
pub mod inventory;
pub mod machines;
pub mod metrics;
pub mod network;
pub mod observation;
mod operator;
pub mod ownership;
pub mod plan;
pub mod record;
mod release;
pub mod report;
pub mod requests;
pub mod retirement;
pub mod rollback;
pub mod rollout;
mod services;
pub mod state;
mod storage;
mod suppliers;
pub mod worker;

pub use application::configuration::site_configuration;
pub use application::process::Launch;
pub use definition::languages::Language;
pub use definition::packages::PackageError;
pub use definition::{Definition, DefinitionError, DefinitionOutput};
pub use delivery::errors::DeliveryError;
pub use delivery::github::GitHubError;
pub use delivery::preview::PreviewError;
pub use errors::class::FailureClass;
pub use errors::{Cancel, DeploymentError, Exchange, Foreign, RecordError, Recovery};
