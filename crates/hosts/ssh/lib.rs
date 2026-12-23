#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

pub mod connection;
mod errors;
pub mod exec;
pub mod file;
pub mod forward;
#[cfg(feature = "terminal")]
mod shell;

pub use errors::{SignalExit, SshError, Unended};
