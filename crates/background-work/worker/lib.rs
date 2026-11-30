use std::io;
use std::sync::Arc;

use croner::CronError;
use tokio::task::JoinError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum OperationKind {
    Step,
    Sleep,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Code {
    Lapsed,
    Unknown,
    Unfit,
    Diverged,
    Misdirected,
    Unreachable,
    Rollback,
    Resources,
    Unavailable,
    Intervention,
    System,
    Refused,
}

impl Code {
    #[must_use]
    pub const fn transient(self) -> bool {
        match self {
            Self::Unreachable | Self::Rollback | Self::Resources | Self::Unavailable | Self::Intervention | Self::System => true,
            Self::Lapsed | Self::Unknown | Self::Unfit | Self::Diverged | Self::Misdirected | Self::Refused => false,
        }
    }
}

#[cfg(feature = "postgres")]
impl From<&sqlx::Error> for Code {
    fn from(value: &sqlx::Error) -> Self {
        match value {
            sqlx::Error::Database(answer) => match answer.code().as_deref().map(|code| (code, code.get(..2))) {
                Some(("ZW001", _)) => Self::Lapsed,
                Some(("ZW002", _)) => Self::Unknown,
                Some(("ZW003", _)) => Self::Unfit,
                Some(("ZW004", _)) => Self::Diverged,
                Some(("ZW005", _)) => Self::Misdirected,
                Some((_, Some("08"))) => Self::Unreachable,
                Some((_, Some("40"))) => Self::Rollback,
                Some((_, Some("53"))) => Self::Resources,
                Some((_, Some("55"))) => Self::Unavailable,
                Some((_, Some("57"))) => Self::Intervention,
                Some((_, Some("58"))) => Self::System,
                Some(_) | None => Self::Refused,
            },
            sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed =>
                Self::Unreachable,
            _ => Self::Refused,
        }
    }
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{kind} {name}")]
pub struct Operation {
    pub kind: OperationKind,
    pub name: String,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, thiserror::Error)]
pub enum WorkerError {
    #[error("cron expression `{expression}` holds a list with an empty element")]
    EmptyElement { expression: String },
    #[error("cron expression `{expression}` is refused")]
    Cron { expression: String, source: CronError },
    #[error("a worker opened on the PostgreSQL store, which this build of the core leaves out")]
    Unbuilt,
    #[error("the runtime the core builds for a process with none did not start")]
    Runtime { source: Arc<io::Error> },
    #[error("delivery {delivery} of {id} holds no lease of this worker")]
    Unheld { id: String, delivery: String },
    #[error("job {id} met {met}, where its run recorded {recorded}")]
    Diverged { id: String, recorded: Operation, met: Operation },
    #[error("the core's task ended before it answered")]
    Ended { source: Option<Arc<JoinError>> },
    #[cfg(feature = "postgres")]
    #[error(
        "the database holds {} of the work schema, where this core reads versions {} to {}",
        core::fmt::from_fn(|formatter| match installed {
            Some(held) => write!(formatter, "version {held}"),
            None => formatter.write_str("no version"),
        }),
        crate::postgres::MINIMUM,
        crate::postgres::version()
    )]
    Version { installed: Option<i64> },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}")]
    Store { code: Code, source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("the store answered no renewal before the earliest deadline of its leases")]
    Unrenewed,
    #[cfg(feature = "postgres")]
    #[error("the work schema did not install")]
    Install { source: Arc<sqlx::migrate::MigrateError> },
}

impl WorkerError {
    #[must_use]
    pub const fn code(&self) -> Option<Code> {
        match self {
            Self::Diverged { id: _, recorded: _, met: _ } => Some(Code::Diverged),
            Self::Unheld { id: _, delivery: _ } => Some(Code::Lapsed),
            #[cfg(feature = "postgres")]
            Self::Store { code, source: _ } => Some(*code),
            #[cfg(feature = "postgres")]
            Self::Unrenewed => Some(Code::Unreachable),
            #[cfg(feature = "postgres")]
            Self::Version { installed: _ } | Self::Install { source: _ } => None,
            Self::EmptyElement { expression: _ } | Self::Cron { expression: _, source: _ } | Self::Unbuilt | Self::Runtime { source: _ } | Self::Ended { source: _ } => None,
        }
    }

    #[must_use]
    pub fn transient(&self) -> bool { self.code().is_some_and(Code::transient) }
}

#[cfg(feature = "postgres")]
impl From<sqlx::Error> for WorkerError {
    fn from(value: sqlx::Error) -> Self { Self::Store { code: Code::from(&value), source: Arc::new(value) } }
}

#[cfg(feature = "postgres")]
impl From<sqlx::migrate::MigrateError> for WorkerError {
    fn from(value: sqlx::migrate::MigrateError) -> Self { Self::Install { source: Arc::new(value) } }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod decisions;
mod memory;
mod messages;
#[cfg(feature = "postgres")]
mod postgres;
mod task;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use decisions::{Channel, Cron};
pub use messages::{
    Answer, Attempts, Call, Cancel, Complete, Envelope, InitialPosition, Lease, Open, Outcome, Poll, PositiveDuration, Queue, Reason, Reply, Retry, Send, Source, Stop, Stream, Waited,
};
#[cfg(feature = "postgres")]
pub use postgres::{Disposition, Home, MINIMUM, Sender, Swept, append, complete, install, journal, lift, reopen, retire, send, sweep, transfer, trim, version};
pub use task::{MemoryQueue, Opened, Worker};
