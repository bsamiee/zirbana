#[cfg(feature = "postgres")]
use core::num::TryFromIntError;
use std::io;
use std::sync::Arc;

use croner::CronError;
#[cfg(feature = "postgres")]
use tokio::sync::oneshot::error::RecvError;
use tokio::task::JoinError;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("cron expression `{expression}` holds {count} fields, where a cron expression holds five")]
    Fields { expression: String, count: usize },
    #[error("cron expression `{expression}` holds a list with an empty element")]
    Element { expression: String },
    #[error("cron expression `{expression}` is refused")]
    Cron { expression: String, source: CronError },
    #[cfg(not(feature = "postgres"))]
    #[error("a worker opened on the PostgreSQL store, which this build of the core leaves out")]
    Unbuilt,
    #[error("the runtime the core builds for a process with none did not start")]
    Runtime { source: Arc<io::Error> },
    #[cfg(feature = "postgres")]
    #[error("the database holds version {installed} of the work schema, where this core reads version {}", crate::postgres::VERSION)]
    Version { installed: i32 },
    #[cfg(feature = "postgres")]
    #[error(transparent)]
    Store(sqlx::Error),
    #[cfg(feature = "postgres")]
    #[error(transparent)]
    Refused(sqlx::Error),
    #[cfg(feature = "postgres")]
    #[error("the server answered text the core cannot read")]
    Answer(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[cfg(feature = "postgres")]
    #[error("the server leased attempt {attempt}, where attempts count from one")]
    Attempt { attempt: i32, source: TryFromIntError },
    #[cfg(feature = "postgres")]
    #[error("the statement carrying {sends} gathered sends failed")]
    Gathered { sends: usize, source: Arc<sqlx::Error> },
    #[cfg(feature = "postgres")]
    #[error("the send ended before the server answered it")]
    Unanswered(#[from] RecvError),
    #[error("the worker's task stopped before it shut down")]
    Task { source: Arc<JoinError> },
    #[error("the worker shut down, and the memory queue it held with it")]
    Ended,
}

#[cfg(feature = "postgres")]
impl From<sqlx::Error> for WorkerError {
    fn from(value: sqlx::Error) -> Self { if transient(&value) { Self::Store(value) } else { Self::Refused(value) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "postgres")]
pub(crate) fn transient(failure: &sqlx::Error) -> bool {
    match failure {
        sqlx::Error::Database(answer) => answer.code().is_some_and(|code| matches!(code.get(..2), Some("08" | "40" | "53" | "57" | "58"))),
        sqlx::Error::Io(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed => true,
        _ => false,
    }
}
