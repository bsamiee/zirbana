#![feature(default_field_values, error_reporter, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "bindings")]
pub mod bindings;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "resources")]
pub mod resources;

mod errors;
mod job;
mod memory;
mod schedule;
mod worker;
mod workflow;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::{ErrorCode, JobsError, StepError};
pub use job::{
    Cancellation, CancellationReason, Completion, DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, GroupChange, InitialPosition, JobStatus, Lease, NewJob, Outcome, Replay, StreamOrigin,
};
pub use memory::MemoryQueue;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;
pub use schedule::{Cron, DstRule, DurationError, MissedTimes, PositiveDuration, Schedule, ScheduleError};
pub use worker::{RetryPolicy, Worker, WorkerConfig, WorkerEvent};
pub use workflow::{Ask, Delivery, Operation, OperationKind, SignalResult};
