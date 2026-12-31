#![feature(array_try_map, default_field_values, error_reporter, impl_restriction, io_error_more, iter_next_chunk)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod cloud_init;
pub mod commands;
mod errors;
pub mod facts;
pub mod files;
pub mod forwarding;
mod locks;
mod machine;
pub mod packages;
#[cfg(feature = "ssh")]
mod ssh;
pub mod sysctl;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::{ConnectionError, MachineError};
pub use locks::ShellSession;
pub use machine::{Connection, Duplex, Endpoint, Forward, Machine, Privilege};
