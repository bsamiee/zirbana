#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod authentication;
pub mod authorized_keys;
mod client;
mod connection;
mod errors;
pub mod forwarding;
pub mod host_keys;
mod sessions;
mod terminal;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Client, ClientConfig, ConnectionGroup, wait_for_login};
pub use errors::{NoExitStatus, SshError};
pub use russh::AlgorithmKind;
