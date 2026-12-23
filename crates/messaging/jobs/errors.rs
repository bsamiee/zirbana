use std::sync::Arc;

use tokio::task::JoinError;

use crate::workflow::Operation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum ErrorCode {
    Closed,
    LeaseExpired,
    UnknownQueue,
    InvalidArgument,
    NonDeterministic,
    WrongQueueKind,
    Unreachable,
    Rollback,
    Resources,
    Unavailable,
    OperatorIntervention,
    System,
    Refused,
}

impl ErrorCode {
    #[must_use]
    pub const fn is_transient(self) -> bool {
        match self {
            Self::Unreachable | Self::Rollback | Self::Resources | Self::Unavailable | Self::OperatorIntervention | Self::System => true,
            Self::Closed | Self::LeaseExpired | Self::UnknownQueue | Self::InvalidArgument | Self::NonDeterministic | Self::WrongQueueKind | Self::Refused => false,
        }
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum JobsError {
    #[error("delivery {delivery} of {id} holds no lease of this worker")]
    LeaseLost { id: String, delivery: String },
    #[error("job {id} met {met}, where its run recorded {recorded}")]
    NonDeterministic { id: String, recorded: Operation, met: Operation },
    #[error("the worker task ended before answering")]
    WorkerStopped { source: Option<Arc<JoinError>> },
    #[error("the store returned an unexpected reply")]
    UnexpectedReply,
    #[error("this delivery cannot {operation}")]
    UnsupportedOperation { operation: &'static str },
    #[error("stream position {position} exceeds the supported range")]
    Position { position: u64 },
    #[error("the payload could not be encoded")]
    Payload { source: Arc<serde_json::Error> },
    #[error("the payload could not be decoded")]
    Decode { source: Arc<serde_path_to_error::Error<serde_json::Error>> },
    #[cfg(feature = "postgres")]
    #[error("invalid job identity {id}")]
    JobIdentity { id: String, source: uuid::Error },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the commit")]
    CommitUnknown { source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the send of {id}")]
    SendUnconfirmed { id: String, source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}")]
    Store { code: ErrorCode, source: Arc<sqlx::Error> },
}

impl JobsError {
    #[must_use]
    pub const fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::NonDeterministic { .. } => Some(ErrorCode::NonDeterministic),
            Self::LeaseLost { .. } => Some(ErrorCode::LeaseExpired),
            Self::UnsupportedOperation { .. } | Self::Position { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            #[cfg(feature = "postgres")]
            Self::CommitUnknown { .. } | Self::SendUnconfirmed { .. } | Self::JobIdentity { .. } => None,
            Self::WorkerStopped { .. } | Self::UnexpectedReply | Self::Payload { .. } | Self::Decode { .. } => None,
        }
    }

    #[must_use]
    pub const fn is_transient(&self) -> bool { matches!(self.code(), Some(code) if code.is_transient()) }

    #[cfg(feature = "postgres")]
    #[must_use]
    pub fn database_error(&self) -> Option<&sqlx::postgres::PgDatabaseError> {
        match self {
            Self::Store { source, .. } | Self::CommitUnknown { source } | Self::SendUnconfirmed { source, .. } => source.as_database_error()?.try_downcast_ref(),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for JobsError {
    fn from(source: serde_json::Error) -> Self { Self::Payload { source: Arc::new(source) } }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for JobsError {
    fn from(source: serde_path_to_error::Error<serde_json::Error>) -> Self { Self::Decode { source: Arc::new(source) } }
}

#[derive(Debug, thiserror::Error)]
pub enum StepError<E> {
    #[error(transparent)]
    Worker(#[from] JobsError),
    #[error(transparent)]
    Handler(E),
}

impl From<StepError<Self>> for JobsError {
    fn from(error: StepError<Self>) -> Self {
        match error {
            StepError::Worker(error) | StepError::Handler(error) => error,
        }
    }
}
