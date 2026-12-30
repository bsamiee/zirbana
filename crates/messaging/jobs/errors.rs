use std::io::ErrorKind;
use std::sync::Arc;

use serde::Serialize;
#[cfg(feature = "bindings")]
use serde::{Deserialize, Deserializer};
#[cfg(feature = "postgres")]
use sqlx::error::DatabaseError;
use tokio::task::JoinError;
use uuid::Uuid;
#[cfg(feature = "postgres")]
use zirbana_postgres::errors::Cause;

use crate::job::{CancellationReason, Lease, Outcome};
use crate::message::{MessageSchemaError, Mismatch};
#[cfg(feature = "postgres")]
use crate::postgres::moves::Obstacle;
use crate::{operation::Operation, schedule::Schedule};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CODES]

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
impl ErrorCode {
    fn from_state(state: &str) -> Option<Self> {
        match state {
            "JB001" => Some(Self::LeaseExpired),
            "JB002" => Some(Self::UnknownQueue),
            "JB003" => Some(Self::InvalidArgument),
            "JB004" => Some(Self::NonDeterministic),
            "JB005" => Some(Self::WrongQueueKind),
            "JB006" => Some(Self::QueueRetired),
            _ => None,
        }
    }

    #[cfg(feature = "bindings")]
    pub(crate) fn deserialize_state<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Self>, D::Error> {
        Option::<String>::deserialize(deserializer).map(|state| state.as_deref().and_then(Self::from_state))
    }
}

#[cfg(feature = "postgres")]
impl From<&sqlx::Error> for ErrorCode {
    fn from(source: &sqlx::Error) -> Self {
        let state = source.as_database_error().and_then(DatabaseError::code);
        state.as_deref().and_then(Self::from_state).unwrap_or_else(|| match Cause::from(source) {
            Cause::Unreachable | Cause::Busy => Self::Unavailable,
            _ => Self::Refused,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Failure {
    pub(crate) reason: Option<String>,
    pub(crate) code: Option<ErrorCode>,
}

impl From<&JobsError> for Failure {
    fn from(error: &JobsError) -> Self { Self { reason: Some(error.to_string()), code: error.code() } }
}

impl<E> From<&StepError<E>> for Failure {
    fn from(error: &StepError<E>) -> Self {
        match error {
            StepError::Worker(error) => Self::from(error),
            StepError::Handler(_) | StepError::Supplier { .. } => Self::default(),
        }
    }
}

// --- [ERRORS]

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
    #[error("effect {key} was not dispatched, as its attempt ends ({reason})")]
    Undispatched { key: Uuid, reason: CancellationReason },
    #[error("the effect of step `{step}` asks for a {operation}. Ask for it after the step")]
    PauseInStep { step: String, operation: Operation },
    #[error("the worker task ended before answering")]
    WorkerStopped { source: Option<Arc<JoinError>> },
    #[error("the worker stopped with {} outstanding deliveries and {} unconfirmed delivery IDs", leases.len(), unconfirmed.len())]
    IncompleteShutdown { leases: Vec<Lease>, unconfirmed: Vec<Uuid> },
    #[error("this store cannot {operation}")]
    UnsupportedOperation { operation: &'static str },
    #[error(transparent)]
    Mismatch(#[from] Mismatch),
    #[error(transparent)]
    MessageSchema(#[from] Arc<MessageSchemaError>),
    #[error("schedule `{}` sends its due time as text, which the schema of its queue refuses", schedule.cron)]
    RefusedSchedule { schedule: Box<Schedule>, source: Mismatch },
    #[error("a payload is not the JSON it stands for")]
    Payload { source: Arc<serde_path_to_error::Error<serde_json::Error>> },
    #[cfg(feature = "postgres")]
    #[error("PostgreSQL did not confirm the commit: {cause}")]
    CommitUnknown { cause: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("no login reaches {destination}, which receives {}", queues.join(", "))]
    UnknownDestination { destination: String, queues: Vec<String> },
    #[cfg(feature = "postgres")]
    #[error("{destination} stores no queue or stream {} of the kind its sender declares", queues.join(", "))]
    MissingQueues { destination: String, queues: Vec<String> },
    #[cfg(feature = "postgres")]
    #[error("{destination} leads to another database than the one that receives {}", queues.join(", "))]
    UnexpectedReceiver { destination: String, queues: Vec<String> },
    #[cfg(feature = "postgres")]
    #[error("{queue} cannot move, as {obstacle}")]
    MoveRefused { queue: String, obstacle: Obstacle },
    #[cfg(feature = "postgres")]
    #[error("the store answered {code}: {cause}")]
    Store { code: ErrorCode, cause: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("could not reconcile job schema {schema}")]
    Schema { schema: String, source: Arc<zirbana_postgres::PostgresError> },
    #[cfg(feature = "postgres")]
    #[error("another session uses job schema {schema}")]
    SchemaInUse { schema: String, source: Arc<zirbana_postgres::PostgresError> },
}

impl JobsError {
    #[must_use]
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::UnreadSteps { .. } | Self::ChangedStep { .. } => Some(ErrorCode::NonDeterministic),
            Self::LeaseLost { .. } => Some(ErrorCode::LeaseExpired),
            Self::InvalidStep { .. }
            | Self::UnfinishedStep { .. }
            | Self::PauseInStep { .. }
            | Self::UnsupportedOperation { .. }
            | Self::Mismatch(_)
            | Self::MessageSchema(_)
            | Self::RefusedSchedule { .. }
            | Self::Payload { .. } => Some(ErrorCode::InvalidArgument),
            #[cfg(feature = "postgres")]
            Self::UnknownDestination { .. } | Self::MoveRefused { .. } => Some(ErrorCode::Refused),
            #[cfg(feature = "postgres")]
            Self::MissingQueues { .. } => Some(ErrorCode::UnknownQueue),
            #[cfg(feature = "postgres")]
            Self::Store { code, .. } => Some(*code),
            #[cfg(feature = "postgres")]
            Self::Schema { source, .. } => Some(source.query().map_or(ErrorCode::Refused, ErrorCode::from)),
            #[cfg(feature = "postgres")]
            Self::SchemaInUse { .. } | Self::UnexpectedReceiver { .. } => Some(ErrorCode::Unavailable),
            #[cfg(feature = "postgres")]
            Self::CommitUnknown { .. } => None,
            Self::WorkerStopped { .. } | Self::IncompleteShutdown { .. } | Self::ExternalUnknown { .. } | Self::ExternalAbsent { .. } | Self::Undispatched { .. } => None,
        }
    }

    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            #[cfg(feature = "postgres")]
            Self::Schema { source, .. } | Self::SchemaInUse { source, .. } => source.kind(),
            #[cfg(feature = "postgres")]
            Self::Store { code: ErrorCode::Unavailable | ErrorCode::Refused, cause } => Cause::from(cause.as_ref()).into(),
            #[cfg(feature = "postgres")]
            Self::CommitUnknown { .. } => ErrorKind::ConnectionAborted,
            Self::WorkerStopped { .. } | Self::IncompleteShutdown { .. } => ErrorKind::Other,
            transient if transient.is_transient() => ErrorKind::HostUnreachable,
            expired if expired.code() == Some(ErrorCode::LeaseExpired) => ErrorKind::Interrupted,
            _ => ErrorKind::InvalidInput,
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

#[derive(Debug, Clone, thiserror::Error)]
pub enum Pause {
    #[error("the job is suspended until its sleep or wait is over")]
    Suspended,
    #[error(transparent)]
    Failed(#[from] JobsError),
}

impl From<StepError<Self>> for Outcome {
    fn from(error: StepError<Self>) -> Self {
        match error {
            StepError::Worker(error) => error.into(),
            StepError::Handler(outcome) | StepError::Supplier { source: outcome, .. } => outcome,
        }
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lease {
    pub(crate) const fn lost(&self) -> JobsError { JobsError::LeaseLost { id: self.id, delivery: self.delivery } }
}
