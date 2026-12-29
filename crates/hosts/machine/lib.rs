#![feature(array_try_map, default_field_values, error_reporter, iter_next_chunk)]
#![cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, clippy::unused_async, reason = "The `ssh` feature reads and awaits a connection in these operations"))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod cloud_init;
pub mod commands;
pub mod docker;
mod errors;
pub mod facts;
pub mod files;
pub mod firewall;
mod locks;
mod machine;
pub mod maintenance;
pub mod mounts;
mod packages;
pub mod sysctl;
mod units;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::MachineError;
pub use machine::Machine;
