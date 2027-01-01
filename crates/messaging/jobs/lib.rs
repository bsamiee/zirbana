#![feature(default_field_values)]
#![cfg_attr(feature = "runtime", feature(error_reporter, nonpoison_mutex, sync_nonpoison, type_changing_struct_update))]

// --- [MODULES] -------------------------------------------------------------------------

mod schedule;

cfg_select! {
    feature = "runtime" => {
        mod configuration;
        mod errors;
        mod job;
        mod memory;
        mod message;
        #[cfg_attr(not(feature = "postgres"), expect(unreachable_pub, reason = "Only `bindings` makes the calls of a worker in another language public"))]
        mod operation;
        mod store;
        mod worker;
    }
    _ => {}
}

cfg_select! {
    feature = "postgres" => {
        pub mod bindings;
        pub mod postgres;
        pub mod resources;
    }
    _ => {}
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use croner::parser::FixedTimeRule;
pub use schedule::{Cron, DurationError, MissedTimes, PositiveDuration, Schedule, ScheduleError};

cfg_select! {
    feature = "runtime" => {
        pub use configuration::{RetryPolicy, WorkerConfig, WorkerOrigin};
        pub use errors::{ErrorCode, JobsError};
        pub use job::{
            CancellationReason, DeadLetter, DeadLetterCause, DeadLetterFilter, Envelope, GroupChange, InitialPosition, IntoOutcome, JobStatus, Jobs, Lease, NewJob, NewRecord, Occurrence, Outcome,
            ParseError, PendingEffect, Records, Replay, StreamOrigin,
        };
        pub use memory::MemoryQueue;
        pub use message::{MessageSchema, MessageSchemaError, Mismatch};
        pub use operation::{Operation, SignalResult};
        pub use store::{Draining, WorkerActivity};
        pub use worker::Worker;
        pub use worker::delivery::{Cancellation, Delivery, EffectOutcome, Steps};
    }
    _ => {}
}

cfg_select! {
    feature = "postgres" => {
        pub use postgres::Postgres;
    }
    _ => {}
}
