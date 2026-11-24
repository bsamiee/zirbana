//! Background work of any program: poll and complete on serialized messages, stores, decisions, and the typed Rust API over them.
#![feature(default_field_values)]

mod decisions;
mod memory;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "valkey")]
mod valkey;

pub use decisions::{Cron, Dead, LEASE, Next, Outcome, Retry, WorkerError, delay, next, renewals, slot};
