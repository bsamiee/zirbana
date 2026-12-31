use std::io::{self, ErrorKind};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Subject, Unread};
use crate::stores::Hold;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Need {
    #[display("the schedule still keeps it")]
    Recent,
    #[display("its own end is {_0}")]
    Until(#[schemars(with = "String")] Timestamp),
    #[display("it was made on request")]
    Requested,
    #[display("the store holds it {_0}")]
    Held(Hold),
    #[display("request {request} needs it")]
    Reserved { request: Uuid },
    #[display("no newer one was rehearsed")]
    Proven,
    #[display("its deletion has not succeeded yet. The next run tries again")]
    Overdue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("is missing. List the subject to select another one")]
    Missing,
    #[error("holds other contents, or another capture time, description or version. Save a new capture under a new ID")]
    Conflict,
    #[error("is damaged. Its contents have SHA-256 {} and not the saved digest. Restore another one", hex::encode(.actual))]
    Damaged { actual: [u8; 32] },
    #[error("has a deletion {request} without an outcome. Release it once its process has ended")]
    Deleting { request: Uuid },
    #[error("cannot be deleted, as {0}")]
    Needed(Need),
}

impl Problem {
    pub(crate) fn of(self, subject: &Subject, id: Uuid) -> RepositoryError { RepositoryError::Archive { subject: subject.clone(), id, problem: self } }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) {problem}")]
    Archive { subject: Subject, id: Uuid, problem: Problem },
    #[error("cannot read or write the description of the archive for `{subject}` ({id})")]
    Description { subject: Subject, id: Uuid, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("request {request} for `{subject}` was released. Start a new one")]
    Released { subject: Subject, request: Uuid },
    #[error("the run had to stop before it was done with `{subject}`. The next run goes on there")]
    Unreached { subject: Subject },
    #[error("request {request} works on `{subject}`. Repeat this once it has ended, or after the term of its lease if its process died")]
    Leased { subject: Subject, request: Uuid },
    #[error("the lease on `{subject}` could not be renewed in time, so another request can work on it")]
    Lapsed { subject: Subject, source: Option<Box<Self>> },
    #[error(transparent)]
    Unread(Box<Unread>),
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}

impl RepositoryError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Source(source) => source.kind(),
            Self::Storage(source) => source.kind(),
            Self::Archive { problem: Problem::Deleting { .. } | Problem::Needed(_), .. } | Self::Leased { .. } | Self::Released { .. } | Self::Unreached { .. } => ErrorKind::ResourceBusy,
            Self::Lapsed { .. } => ErrorKind::Interrupted,
            Self::Archive { problem: Problem::Missing, .. } => ErrorKind::NotFound,
            Self::Archive { problem: Problem::Conflict, .. } => ErrorKind::AlreadyExists,
            Self::Archive { problem: Problem::Damaged { .. }, .. } | Self::Description { .. } | Self::Unread(_) => ErrorKind::InvalidData,
        }
    }
}

impl From<Unread> for RepositoryError {
    fn from(unread: Unread) -> Self { Self::Unread(Box::new(unread)) }
}
