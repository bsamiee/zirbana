#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod authentication;
mod client;
mod errors;
pub mod forwarding;
pub mod host_keys;
mod sessions;
mod terminal;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, ClientConfig, ConnectionGroup};
pub use errors::{NoExitStatus, SshError};
