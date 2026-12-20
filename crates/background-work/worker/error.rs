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
    Closed,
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
            Self::Closed | Self::Lapsed | Self::Unknown | Self::Unfit | Self::Diverged | Self::Misdirected | Self::Refused => false,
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
pub enum Fault {
    #[error("cron expression `{expression}` is refused")]
    Cron { expression: String, source: CronError },
    #[error("time zone `{name}` is refused")]
    TimeZone { name: String, source: jiff::Error },
    #[error("delivery {delivery} of {id} holds no lease of this worker")]
    Unheld { id: String, delivery: String },
    #[error("job {id} met {met}, where its run recorded {recorded}")]
    Diverged { id: String, recorded: Operation, met: Operation },
    #[error("the worker task ended before answering")]
    Ended { source: Option<Arc<JoinError>> },
    #[error("the journal returned an unexpected reply")]
    UnexpectedReply,
    #[error("this delivery cannot {operation}")]
    StreamOperation { operation: &'static str },
    #[cfg(feature = "postgres")]
    #[error("invalid job identity {id}")]
    JobIdentity { id: String, source: uuid::Error },
    #[error("stream position {position} exceeds the supported range")]
    Position { position: u64 },
    #[error("the payload could not be encoded")]
    Payload { source: Arc<serde_json::Error> },
    #[error("the payload could not be decoded at {source}")]
    Decode { source: Arc<serde_path_to_error::Error<serde_json::Error>> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the commit")]
    CommitUnknown { source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the send of {id}")]
    SendUnconfirmed { id: String, source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("the work schema cannot reconcile {object} in place")]
    Structure { object: String },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}")]
    Store { code: Code, source: Arc<sqlx::Error> },
}

impl Fault {
    #[must_use]
    pub const fn code(&self) -> Option<Code> {
        match self {
            Self::Diverged { .. } => Some(Code::Diverged),
            Self::Unheld { .. } => Some(Code::Lapsed),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            Self::StreamOperation { .. } | Self::Position { .. } => Some(Code::Unfit),
            #[cfg(feature = "postgres")]
            Self::Structure { .. } | Self::CommitUnknown { .. } | Self::SendUnconfirmed { .. } | Self::JobIdentity { .. } => None,
            Self::Cron { .. } | Self::TimeZone { .. } | Self::Ended { .. } | Self::UnexpectedReply | Self::Payload { .. } | Self::Decode { .. } => None,
        }
    }

    #[must_use]
    pub const fn transient(&self) -> bool { matches!(self.code(), Some(code) if code.transient()) }

    #[cfg(feature = "postgres")]
    #[must_use]
    pub fn database_error(&self) -> Option<&sqlx::postgres::PgDatabaseError> {
        match self {
            Self::Store { source, .. } | Self::CommitUnknown { source } | Self::SendUnconfirmed { source, .. } => source.as_database_error()?.try_downcast_ref(),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for Fault {
    fn from(source: serde_json::Error) -> Self { Self::Payload { source: Arc::new(source) } }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for Fault {
    fn from(source: serde_path_to_error::Error<serde_json::Error>) -> Self { Self::Decode { source: Arc::new(source) } }
}

impl Fault {
    pub(crate) const fn commit_unknown(&self) -> bool {
        match self {
            #[cfg(feature = "postgres")]
            Self::CommitUnknown { .. } => true,
            _ => false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StepFailure<E> {
    #[error(transparent)]
    Worker(#[from] Fault),
    #[error(transparent)]
    Effect(E),
}

impl From<StepFailure<Self>> for Fault {
    fn from(error: StepFailure<Self>) -> Self {
        match error {
            StepFailure::Worker(error) | StepFailure::Effect(error) => error,
        }
    }
}
