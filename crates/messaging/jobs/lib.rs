#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

#[cfg(feature = "bindings")]
pub mod bindings;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "resources")]
pub mod resources;

mod duration;
mod errors;
mod job;
mod memory;
mod retry;
mod schedule;
mod worker;
mod workflow;

pub use duration::PositiveDuration;
pub use errors::{ErrorCode, JobsError, StepError};
pub use job::{Cancellation, CancellationReason, Completion, DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, InitialPosition, JobStatus, Lease, NewJob, Outcome, Replay, StreamOrigin};
pub use memory::MemoryQueue;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;
pub use retry::RetryPolicy;
pub use schedule::{Cron, DstRule, MissedTimes, Schedule, ScheduleError};
pub use worker::{Worker, WorkerConfig, WorkerEvent};
pub use workflow::{Delivery, Operation, OperationKind, SignalResult};
