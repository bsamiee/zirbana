#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

pub mod authentication;
mod client;
pub mod commands;
mod errors;
pub mod files;
pub mod forwarding;
pub mod host_keys;
#[cfg(feature = "terminal")]
mod terminal;

pub use client::{Client, ClientConfig};
pub use errors::{ExitSignal, NoExitStatus, SshError};
