use std::sync::Arc;

use serde::Serialize;
#[cfg(feature = "postgres")]
use sqlx::error::DatabaseError;
use tokio::task::JoinError;
use uuid::Uuid;
#[cfg(feature = "postgres")]
use zirbana_postgres::errors::Cause;

use crate::{job::Lease, workflow::OperationKind};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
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
        match source.as_database_error().and_then(DatabaseError::code).as_deref() {
            Some("JB001") => Self::LeaseExpired,
            Some("JB002") => Self::UnknownQueue,
            Some("JB003") => Self::InvalidArgument,
            Some("JB004") => Self::NonDeterministic,
            Some("JB005") => Self::WrongQueueKind,
            Some("JB006") => Self::QueueRetired,
            _ => match Cause::from(source) {
                Cause::Unreachable | Cause::Busy => Self::Unavailable,
                _ => Self::Refused,
            },
        }
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum JobsError {
    #[error("delivery {delivery} of {id} holds no lease of this worker")]
    LeaseLost { id: Uuid, delivery: Uuid },
    #[error("job {id} completed before it read all of its recorded operations")]
    UnreadSteps { id: Uuid },
    #[error("job {id} cannot replay step `{name}` with this workflow")]
    ChangedStep { id: Uuid, name: String },
    #[error("request {request} does not match an open workflow step")]
    InvalidStep { request: u32 },
    #[error("step `{step}` did not finish{}", reason.as_ref().map_or_default(|reason| format!(": {reason}")))]
    UnfinishedStep { step: String, reason: Option<String> },
    #[error("the supplier outcome for effect {key} is unknown{}", receipt.as_ref().map_or_default(|receipt| format!(" (receipt {receipt})")))]
    ExternalUnknown { key: Uuid, receipt: Option<String>, source: Option<Arc<Self>> },
    #[error("the supplier did not apply effect {key}")]
    ExternalAbsent { key: Uuid },
    #[error("the effect of step `{step}` asks for a {kind}. Ask for it after the step")]
    PauseInStep { step: String, kind: OperationKind },
    #[error("the worker task ended before answering")]
    WorkerStopped { source: Option<Arc<JoinError>> },
    #[error("the worker stopped with {} outstanding deliveries and {} unconfirmed delivery IDs", leases.len(), unconfirmed.len())]
    IncompleteShutdown { leases: Vec<Lease>, unconfirmed: Vec<Uuid> },
    #[error("this store cannot {operation}")]
    UnsupportedOperation { operation: &'static str },
    #[error("a payload is not the JSON it stands for")]
    Payload { source: Arc<serde_path_to_error::Error<serde_json::Error>> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the commit: {cause}")]
    CommitUnknown { cause: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("no login reaches {destination}, which receives {}", queues.join(", "))]
    UnknownDestination { destination: String, queues: Vec<String> },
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
            Self::UnreadSteps { .. } | Self::ChangedStep { .. } => Some(ErrorCode::NonDeterministic),
            Self::LeaseLost { .. } => Some(ErrorCode::LeaseExpired),
            Self::InvalidStep { .. } | Self::UnfinishedStep { .. } | Self::PauseInStep { .. } | Self::UnsupportedOperation { .. } | Self::Payload { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::UnknownDestination { .. } => Some(ErrorCode::Refused),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            #[cfg(feature = "postgres")]
            Self::Schema { source, .. } => Some(source.query().map_or(ErrorCode::Refused, ErrorCode::from)),
            #[cfg(feature = "postgres")]
            Self::CommitUnknown { .. } => None,
            Self::WorkerStopped { .. } | Self::IncompleteShutdown { .. } | Self::ExternalUnknown { .. } | Self::ExternalAbsent { .. } => None,
        }
    }

    #[must_use]
    pub fn is_transient(&self) -> bool { self.code() == Some(ErrorCode::Unavailable) }
}

#[cfg(feature = "postgres")]
impl From<sqlx::Error> for JobsError {
    fn from(cause: sqlx::Error) -> Self { Self::Store { code: ErrorCode::from(&cause), cause: Arc::new(cause) } }
}

impl From<serde_json::Error> for JobsError {
    fn from(source: serde_json::Error) -> Self { serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source).into() }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for JobsError {
    fn from(source: serde_path_to_error::Error<serde_json::Error>) -> Self { Self::Payload { source: Arc::new(source) } }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StepError<E> {
    #[error(transparent)]
    Worker(#[from] JobsError),
    #[error("the step callback failed")]
    Handler(#[source] E),
    #[error("the supplier outcome for effect {key} is unknown{}", receipt.as_ref().map_or_default(|receipt| format!(" (receipt {receipt})")))]
    Supplier { key: Uuid, receipt: Option<String>, source: E },
}

impl From<StepError<Self>> for JobsError {
    fn from(error: StepError<Self>) -> Self {
        match error {
            StepError::Worker(error) | StepError::Handler(error) => error,
            StepError::Supplier { key, receipt, source } => Self::ExternalUnknown { key, receipt, source: Some(Arc::new(source)) },
        }
    }
}
