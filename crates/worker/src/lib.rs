//! Background work of any program: poll and complete on serialized messages, stores, decisions, and the typed Rust API over them.
#![feature(default_field_values)]

mod decisions;

pub use croner::{CronError, Direction};
pub use decisions::{Cron, LEASE, Next, Outcome, Retry, WorkerError, next, renewals, slot};
pub use jiff::Timestamp;
