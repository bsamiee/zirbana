#![feature(default_field_values)]
#![cfg_attr(feature = "runtime", feature(error_reporter, nonpoison_mutex, sync_nonpoison))]

// --- [MODULES] -------------------------------------------------------------------------

mod schedule;

cfg_select! {
    feature = "runtime" => {
        #[cfg(feature = "bindings")]
        pub mod bindings;
        #[cfg(feature = "postgres")]
        pub mod postgres;
        #[cfg(feature = "resources")]
        pub mod resources;

        mod configuration;
        mod errors;
        mod job;
        mod memory;
        mod message;
        #[cfg_attr(not(feature = "bindings"), expect(unreachable_pub, reason = "Only `bindings` makes the calls of a worker in another language public"))]
        mod operation;
        mod store;
        mod worker;

        pub use configuration::{RetryPolicy, WorkerConfig, WorkerOrigin};
        pub use errors::{ErrorCode, JobsError, Pause, StepError};
        pub use job::{
            CancellationReason, DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, GroupChange, InitialPosition, IntoOutcome, JobStatus, Jobs, Lease, NewJob, NewRecord, Occurrence,
            OccurrenceError, Outcome, PendingEffect, PositionError, Records, Replay, StreamOrigin,
        };
        pub use memory::MemoryQueue;
        pub use message::{MessageSchema, MessageSchemaError, Mismatch};
        pub use operation::{Operation, SignalResult};
        #[cfg(feature = "postgres")]
        pub use postgres::Postgres;
        pub use store::{Draining, WorkerActivity};
        pub use worker::Worker;
        pub use worker::delivery::{Cancellation, Delivery, EffectOutcome, Settlement, Steps};
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use schedule::{Cron, DstRule, DurationError, MissedTimes, PositiveDuration, Schedule, ScheduleError};
