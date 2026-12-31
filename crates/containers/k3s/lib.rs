#![feature(default_field_values, error_reporter, impl_restriction, mut_restriction)]
#![recursion_limit = "256"]

// --- [MODULES] -------------------------------------------------------------------------

pub mod configuration;
mod connection;
mod convergence;
mod errors;
mod etcd;
pub mod members;
pub mod membership;
pub mod recovery;
pub mod release;
pub mod snapshots;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connection::connect;
pub use convergence::{Approval, Members, Policy};
pub use errors::{K3sError, Unsuitable};
