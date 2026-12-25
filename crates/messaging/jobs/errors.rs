use std::sync::Arc;

use serde::Serialize;
use tokio::task::JoinError;
use uuid::Uuid;

use crate::job::Lease;
use crate::workflow::Operation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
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

#[cfg(feature = "postgres")]
impl From<&sqlx::Error> for ErrorCode {
    fn from(source: &sqlx::Error) -> Self {
        match source {
            sqlx::Error::Database(error) => match error.code().as_deref().map(str::as_bytes) {
                Some(b"JB001") => Self::LeaseExpired,
                Some(b"JB002") => Self::UnknownQueue,
                Some(b"JB003") => Self::InvalidArgument,
                Some(b"JB004") => Self::NonDeterministic,
                Some(b"JB005") => Self::WrongQueueKind,
                Some(b"JB006") => Self::QueueRetired,
                Some(b"25P03" | b"25P04" | b"3D000" | [b'0', b'8', ..] | [b'4', b'0', ..] | [b'5', b'3' | b'5' | b'7' | b'8', ..]) => Self::Unavailable,
                Some(_) | None => Self::Refused,
            },
            sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed => Self::Unavailable,
            _ => Self::Refused,
        }
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum JobsError {
    #[error("delivery {delivery} of {id} holds no lease of this worker")]
    LeaseLost { id: Uuid, delivery: Uuid },
    #[error("job {id} met {met}, where its run recorded {recorded}")]
    NonDeterministic { id: Uuid, recorded: Operation, met: Operation },
    #[error("job {id} completed before it read all of its recorded operations")]
    UnreadSteps { id: Uuid },
    #[error("the worker task ended before answering")]
    WorkerStopped { source: Option<Arc<JoinError>> },
    #[error("the worker stopped before the store confirmed all operations ({} outstanding deliveries)", leases.len())]
    IncompleteShutdown { leases: Vec<Lease> },
    #[error("the store returned an unexpected reply")]
    UnexpectedReply,
    #[error("this store cannot {operation}")]
    UnsupportedOperation { operation: &'static str },
    #[error("a payload is not the JSON it stands for")]
    Payload { source: Arc<serde_path_to_error::Error<serde_json::Error>> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the commit: {cause}")]
    CommitUnknown { cause: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("more than one outbox destination is assigned to queue {queue}")]
    DuplicateDestination { queue: String },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}: {cause}")]
    Store { code: ErrorCode, cause: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("could not reconcile job schema {schema}")]
    Schema { schema: String, source: Arc<zirbana_postgres::PostgresError> },
}

impl JobsError {
    #[must_use]
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::NonDeterministic { .. } | Self::UnreadSteps { .. } => Some(ErrorCode::NonDeterministic),
            Self::LeaseLost { .. } => Some(ErrorCode::LeaseExpired),
            Self::UnsupportedOperation { .. } | Self::Payload { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::DuplicateDestination { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            #[cfg(feature = "postgres")]
            Self::Schema { source, .. } => Some(source.query().map_or(ErrorCode::Refused, ErrorCode::from)),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_transient(&self) -> bool { self.code() == Some(ErrorCode::Unavailable) }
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
