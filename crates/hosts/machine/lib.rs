#![feature(error_reporter, iter_next_chunk, iter_order_by)]
#![cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, clippy::unused_async, reason = "The `ssh` feature reads and awaits a connection in these operations"))]

pub mod cloud_init;
pub mod commands;
pub mod docker;
mod errors;
pub mod facts;
pub mod files;
mod locks;
mod machine;
mod packages;
mod paths;
#[cfg(feature = "opentelemetry")]
mod statistics;
pub mod sysctl;

pub use errors::MachineError;
pub use machine::Machine;
