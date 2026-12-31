use core::error::Error;
use std::io::ErrorKind;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize};
use tokio::task::JoinError;
use uuid::Uuid;

use crate::job::{CancellationReason, Lease, Outcome};
use crate::message::{MessageSchemaError, Mismatch};
use crate::operation::{Failure, Operation};
use crate::schedule::Schedule;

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

impl ErrorCode {
    pub(crate) fn from_state(state: &str) -> Option<Self> {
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

    pub(crate) fn deserialize_state<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Self>, D::Error> {
        Option::<String>::deserialize(deserializer).map(|state| state.as_deref().and_then(Self::from_state))
    }
}

impl From<&JobsError> for Failure {
    fn from(error: &JobsError) -> Self { Self { reason: Some(error.to_string()), code: error.code() } }
}

impl<E> From<&StepError<E>> for Failure {
    fn from(error: &StepError<E>) -> Self {
        match error {
            StepError::Worker(error) => Self::from(error),
            StepError::Handler(_) => Self::default(),
        }
    }
}

// --- [ERRORS]

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum JobsError {
    #[error("delivery {} of job {} is over ({reason})", lease.delivery, lease.id)]
    Revoked { lease: Lease, reason: CancellationReason },
    #[error("job {id} cannot replay {} with this workflow", step.as_ref().map_or_else(|| "all of its recorded steps".to_owned(), |step| format!("step `{step}`")))]
    Diverged { id: Uuid, step: Option<String> },
    #[error("request {request} does not match an open workflow step")]
    InvalidStep { request: u32 },
    #[error("step `{step}` did not finish{}", reason.as_ref().map_or_default(|reason| format!(": {reason}")))]
    UnfinishedStep { step: String, reason: Option<String> },
    #[error("the supplier outcome for effect {key} is unknown{}", receipt.as_ref().map_or_default(|receipt| format!(" (receipt {receipt})")))]
    ExternalUnknown { key: Uuid, receipt: Option<String>, source: Option<Arc<Self>> },
    #[error("effect {key} was not dispatched, as its attempt ends ({reason})")]
    Undispatched { key: Uuid, reason: CancellationReason },
    #[error("{operation} cannot start inside {within}")]
    MisplacedOperation { operation: Operation, within: Operation },
    #[error("the worker task ended before answering")]
    WorkerStopped { source: Arc<JoinError> },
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
    #[error("PostgreSQL did not confirm the commit: {cause}")]
    CommitUnknown { cause: Arc<dyn Error + Send + Sync> },
    #[error("no login reaches {destination}, which receives {}", queues.join(", "))]
    UnknownDestination { destination: String, queues: Vec<String> },
    #[error("{destination} stores no queue or stream {} of the kind its sender declares", queues.join(", "))]
    MissingQueues { destination: String, queues: Vec<String> },
    #[error("{destination} leads to another database than the one that receives {}", queues.join(", "))]
    UnexpectedReceiver { destination: String, queues: Vec<String> },
    #[error("the store answered {code}: {cause}")]
    Store { code: ErrorCode, kind: ErrorKind, cause: Arc<dyn Error + Send + Sync> },
    #[error("could not reconcile job schema {schema}")]
    Schema { schema: String, code: ErrorCode, kind: ErrorKind, source: Arc<dyn Error + Send + Sync> },
}

impl JobsError {
    pub const fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::Diverged { .. } => Some(ErrorCode::NonDeterministic),
            Self::Revoked { .. } => Some(ErrorCode::LeaseExpired),
            Self::InvalidStep { .. }
            | Self::UnfinishedStep { .. }
            | Self::MisplacedOperation { .. }
            | Self::UnsupportedOperation { .. }
            | Self::Mismatch(_)
            | Self::MessageSchema(_)
            | Self::RefusedSchedule { .. }
            | Self::Payload { .. } => Some(ErrorCode::InvalidArgument),
            Self::UnknownDestination { .. } => Some(ErrorCode::Refused),
            Self::MissingQueues { .. } => Some(ErrorCode::UnknownQueue),
            Self::Store { code, .. } | Self::Schema { code, .. } => Some(*code),
            Self::UnexpectedReceiver { .. } => Some(ErrorCode::Unavailable),
            Self::CommitUnknown { .. } | Self::WorkerStopped { .. } | Self::IncompleteShutdown { .. } | Self::ExternalUnknown { .. } | Self::Undispatched { .. } => None,
        }
    }

    pub const fn kind(&self) -> ErrorKind {
        match (self, self.code()) {
            (Self::Schema { kind, .. } | Self::Store { code: ErrorCode::Unavailable | ErrorCode::Refused, kind, .. }, _) => *kind,
            (Self::CommitUnknown { .. }, _) => ErrorKind::ConnectionAborted,
            (Self::WorkerStopped { .. } | Self::IncompleteShutdown { .. }, _) => ErrorKind::Other,
            (_, Some(ErrorCode::Unavailable)) => ErrorKind::HostUnreachable,
            (_, Some(ErrorCode::LeaseExpired)) => ErrorKind::Interrupted,
            (_, Some(ErrorCode::UnknownQueue | ErrorCode::InvalidArgument | ErrorCode::NonDeterministic | ErrorCode::WrongQueueKind | ErrorCode::QueueRetired | ErrorCode::Refused) | None) =>
                ErrorKind::InvalidInput,
        }
    }

    pub const fn is_transient(&self) -> bool { matches!(self.code(), Some(ErrorCode::Unavailable)) }
}

impl From<serde_json::Error> for JobsError {
    fn from(source: serde_json::Error) -> Self { serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source).into() }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for JobsError {
    fn from(source: serde_path_to_error::Error<serde_json::Error>) -> Self { Self::Payload { source: Arc::new(source) } }
}

impl From<StepError<Self>> for Outcome {
    fn from(error: StepError<Self>) -> Self {
        match error {
            StepError::Worker(error) => error.into(),
            StepError::Handler(outcome) => outcome,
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
}

impl From<StepError<Self>> for JobsError {
    fn from(error: StepError<Self>) -> Self {
        let (StepError::Worker(error) | StepError::Handler(error)) = error;
        error
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lease {
    pub(crate) const fn revoked(self, reason: CancellationReason) -> JobsError { JobsError::Revoked { lease: self, reason } }
}
