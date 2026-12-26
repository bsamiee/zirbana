#![feature(default_field_values)]
#![cfg_attr(feature = "runtime", feature(error_reporter, nonpoison_mutex, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "bindings")]
pub mod bindings;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "resources")]
pub mod resources;

#[cfg(feature = "runtime")]
mod errors;
#[cfg(feature = "runtime")]
mod job;
#[cfg(feature = "runtime")]
mod memory;
mod schedule;
#[cfg(feature = "runtime")]
mod worker;
#[cfg(feature = "runtime")]
mod workflow;

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "runtime")]
pub use errors::{ErrorCode, JobsError, StepError};
#[cfg(feature = "runtime")]
pub use job::{
    Cancellation, CancellationReason, Completion, DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, GroupChange, InitialPosition, JobStatus, Lease, NewJob, Outcome, PendingEffect, Replay,
    StreamOrigin,
};
#[cfg(feature = "runtime")]
pub use memory::MemoryQueue;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;
pub use schedule::{Cron, DstRule, DurationError, MissedTimes, PositiveDuration, Schedule, ScheduleError};
#[cfg(feature = "runtime")]
pub use worker::{Draining, RetryPolicy, Worker, WorkerConfig, WorkerEvent};
#[cfg(feature = "runtime")]
pub use workflow::{Ask, Delivery, EffectOutcome, OpenEffect, Operation, OperationKind, SignalResult};
