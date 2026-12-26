#![feature(default_field_values, error_reporter, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod client;
pub mod endpoint;
mod errors;
mod lease;
mod protocol;
pub mod server;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::Client;
pub use errors::{LeaseError, Refusal};
pub use lease::{Handle, Isolation, Lease, LeaseKey, LeaseRequest, LeaseState, ReleaseMode, Status};
