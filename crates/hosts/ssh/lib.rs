#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod authentication;
pub mod authorized_keys;
mod client;
mod connection;
mod endpoint;
mod errors;
pub mod forwarding;
pub mod host_keys;
mod sessions;
mod terminal;
mod transport;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, Destination, Pool, wait_for_login};
pub use connection::{ClientConfig, Connection};
pub use endpoint::Endpoint;
pub use errors::{NoExitStatus, SshError};
pub use russh::{AlgorithmKind, Preferred, keys};
