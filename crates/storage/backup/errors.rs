use core::fmt;
use std::error::Report;
use std::io::{self, ErrorKind};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{ArchiveId, Subject, Unread};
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
    #[display("request {request} needed it, which has ended. The next run can delete it")]
    Released { request: Uuid },
    #[display("no newer one was rehearsed")]
    Proven,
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
    #[error("cannot end unfinished uploads for `{subject}`, so the next run tries again: {}", .failures.iter().map(|(id, source)| format!("{id}: {}", Report::new(source))).join("; "))]
    Unfinished { subject: Subject, failures: Vec<(Uuid, ProviderError)> },
    #[error("the archive {archive} for `{subject}` is past its retention and could not be deleted. The next run tries again")]
    Overdue { subject: Subject, archive: ArchiveId, source: Box<Self> },
    #[error("the run stopped before it was done with `{subject}`{}. The next run goes on there", left_behind(.archives))]
    Unreached { subject: Subject, archives: Vec<ArchiveId> },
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
            Self::Overdue { source, .. } => source.kind(),
            Self::Unfinished { failures, .. } => failures.iter().map(|(_, source)| source.kind()).max_by_key(|kind| *kind == ErrorKind::PermissionDenied).unwrap_or(ErrorKind::Other),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn left_behind(archives: &[ArchiveId]) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match archives {
        [] => Ok(()),
        archives => write!(formatter, ", and left {} past their retention", archives.iter().format(", ")),
    })
}
