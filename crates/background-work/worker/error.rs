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
    #[error("the work schema cannot reconcile {object} in place")]
    Structure { object: String },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}")]
    Store { code: Code, source: Arc<sqlx::Error> },
}

impl WorkerError {
    #[must_use]
    pub const fn code(&self) -> Option<Code> {
        match self {
            Self::Diverged { .. } => Some(Code::Diverged),
            Self::Unheld { .. } => Some(Code::Lapsed),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            #[cfg(feature = "postgres")]
            Self::Structure { .. } => None,
            Self::EmptyElement { .. } | Self::Cron { .. } | Self::Unbuilt | Self::Runtime { .. } | Self::Ended { .. } => None,
        }
    }

    #[must_use]
    pub const fn transient(&self) -> bool { matches!(self.code(), Some(code) if code.transient()) }
}
