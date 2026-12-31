#![feature(associated_type_defaults, error_reporter, impl_restriction, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod client;
pub mod endpoint;
mod errors;
pub mod pool;
mod protocol;
pub mod server;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, Held};
pub use errors::{LeaseError, Refusal};
pub use protocol::{Handle, Lease};
