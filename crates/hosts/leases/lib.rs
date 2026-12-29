#![feature(error_reporter, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod client;
pub mod endpoint;
mod errors;
pub mod pool;
mod protocol;
pub mod server;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::Client;
pub use errors::{LeaseError, Refusal};
pub use pool::{Member, Pool};
pub use protocol::{Handle, Lease};
pub use server::Broker;
