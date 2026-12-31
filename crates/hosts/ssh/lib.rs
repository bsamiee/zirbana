#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod authentication;
pub mod authorized_keys;
mod client;
mod endpoint;
mod errors;
pub mod forwarding;
pub mod host_keys;
mod pool;
mod sessions;
mod terminal;
mod transport;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, ClientConfig, wait_for_login};
pub use endpoint::Endpoint;
pub use errors::{NoExitStatus, SshError};
pub use pool::Pool;
pub use russh::{AlgorithmKind, Preferred, keys};
