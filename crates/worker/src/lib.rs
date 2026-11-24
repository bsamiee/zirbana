//! Background work of any program: poll and complete on serialized messages, stores, decisions, and the typed Rust API over them.
#![feature(btree_cursors, const_convert, const_result_trait_fn, const_trait_impl, default_field_values)]

mod decisions;
mod memory;

pub use croner::{CronError, Direction};
pub use decisions::{Cron, Envelope, Message, Next, Outcome, Poll, Reason, Retry, WorkerError, next, renewals, shutdown, slot};
pub use jiff::Timestamp;
pub use memory::Memory;
