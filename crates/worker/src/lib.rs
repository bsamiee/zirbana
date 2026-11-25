//! Background work of any program: poll and complete on serialized messages, stores, decisions, and the typed Rust API over them.

mod decisions;
mod memory;
#[cfg(feature = "postgres")]
mod postgres;
mod task;

pub use croner::{CronError, Direction};
pub use decisions::{Cause, Cron, Envelope, Message, Next, Open, Outcome, Poll, Reason, Retry, Shutdown, Source, WorkerError, next, renewals, shutdown, slot};
pub use jiff::Timestamp;
pub use memory::Memory;
#[cfg(feature = "postgres")]
pub use postgres::{Disposition, Home, Postgres, PostgresError, Sender, install, log, reopen, retire, sweep, transfer, trim};
pub use task::Worker;
