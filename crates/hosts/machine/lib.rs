#![feature(array_try_map, error_reporter, iter_next_chunk, iter_order_by)]
#![cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, clippy::unused_async, reason = "The `ssh` feature reads and awaits a connection in these operations"))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod cloud_init;
pub mod commands;
pub mod docker;
mod errors;
pub mod facts;
pub mod files;
mod locks;
mod machine;
mod packages;
pub mod sysctl;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::MachineError;
pub use machine::Machine;
