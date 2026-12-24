use std::sync::Arc;

use tokio::task::JoinError;

use crate::job::Lease;
use crate::workflow::Operation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum ErrorCode {
    LeaseExpired,
    UnknownQueue,
    InvalidArgument,
    NonDeterministic,
    WrongQueueKind,
    QueueRetired,
    Unavailable,
    Refused,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum JobsError {
    #[error("delivery {delivery} of {id} holds no lease of this worker")]
    LeaseLost { id: String, delivery: String },
    #[error("job {id} met {met}, where its run recorded {recorded}")]
    NonDeterministic { id: String, recorded: Operation, met: Operation },
    #[error("the worker task ended before answering")]
    WorkerStopped { source: Option<Arc<JoinError>> },
    #[error("the worker stopped before the store confirmed all operations ({} outstanding deliveries)", leases.len())]
    IncompleteShutdown { leases: Vec<Lease> },
    #[error("the store returned an unexpected reply")]
    UnexpectedReply,
    #[error("this worker's store cannot {operation}")]
    UnsupportedOperation { operation: &'static str },
    #[error("a payload is not the JSON it stands for")]
    Payload { source: Arc<serde_path_to_error::Error<serde_json::Error>> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the commit")]
    CommitUnknown { source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("more than one outbox destination is assigned to queue {queue}")]
    DuplicateDestination { queue: String },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}")]
    Store { code: ErrorCode, source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("could not reconcile job schema {schema}")]
    Schema { schema: String, source: Arc<zirbana_postgres::PostgresError> },
}

impl JobsError {
    #[must_use]
    pub const fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::NonDeterministic { .. } => Some(ErrorCode::NonDeterministic),
            Self::LeaseLost { .. } => Some(ErrorCode::LeaseExpired),
            Self::UnsupportedOperation { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::DuplicateDestination { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_transient(&self) -> bool { matches!(self.code(), Some(ErrorCode::Unavailable)) }

    pub(crate) const fn retry_settlement(&self) -> bool {
        #[cfg(feature = "postgres")]
        if matches!(self, Self::CommitUnknown { .. }) {
            return true;
        }
        self.is_transient()
    }
}

impl From<serde_json::Error> for JobsError {
    fn from(source: serde_json::Error) -> Self { serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source).into() }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for JobsError {
    fn from(source: serde_path_to_error::Error<serde_json::Error>) -> Self { Self::Payload { source: Arc::new(source) } }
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
