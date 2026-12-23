#![feature(array_try_from_fn, error_reporter, iter_next_chunk, iter_order_by)]

pub mod cloud_init;
pub mod commands;
pub mod docker;
mod errors;
pub mod facts;
pub mod files;
mod locks;
mod machine;
mod packages;
#[cfg(feature = "opentelemetry")]
mod statistics;
pub mod sysctl;

pub use errors::MachineError;
pub use machine::Machine;
