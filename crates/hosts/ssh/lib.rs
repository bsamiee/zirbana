#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

pub mod authentication;
mod client;
mod commands;
mod errors;
pub mod forwarding;
pub mod host_keys;
mod terminal;

pub use client::{Client, ClientConfig, ConnectionGroup};
pub use errors::{NoExitStatus, SshError};
