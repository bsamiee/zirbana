use core::error::Error;
use core::fmt;
use std::error::Report;
use std::io;
use std::path::PathBuf;

use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::error::SdkError;
use http::{Method, StatusCode};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use zirbana::names::Name;

use crate::environment::Holder;
use crate::journal::{OperationId, Revision};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum StateLocation {
    #[display("`{}`", _0.display())]
    File(PathBuf),
    #[display("`{object}` of `{bucket}`")]
    Object { bucket: String, object: String },
}

#[derive(Debug, thiserror::Error)]
pub enum StateFailure {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("`environment:{environment}` of backend `{backend}` is held {holder}")]
    Held { backend: Name, environment: Name, holder: Box<Holder> },
    #[error("state claim {} is held{}", .at.display(), fmt::from_fn(|out| .holder.as_ref().map_or(Ok(()), |held| write!(out, " {held}"))))]
    FileHeld { at: PathBuf, holder: Option<Box<Holder>> },
    #[error("the state at {at} changed after this run read it")]
    Changed { at: StateLocation },
    #[error("cannot record {id}: {reason}")]
    Operation { id: Box<OperationId>, reason: String },
    #[error("release {revision} {reason}")]
    Release { revision: Revision, reason: &'static str },
    #[error("{at} holds no state this engine reads")]
    Unread { at: StateLocation, source: Box<dyn Error + Send + Sync> },
    #[error("`{bucket}` does not implement the conditional PutObject required for remote state")]
    Unconditional { bucket: String },
    #[error("`{method}` of {at} {}", .status.map_or_else(|| "had no answer".to_owned(), |status| format!("was answered {status}")))]
    Request { method: Method, at: StateLocation, status: Option<StatusCode>, source: Box<SdkError<aws_sdk_s3::Error, HttpResponse>> },
    #[error("state key input {reason}")]
    Key { reason: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl StateFailure {
    pub(crate) const fn recorded(revision: Revision) -> Self { Self::Release { revision, reason: "is already in the state history" } }

    pub(crate) fn write_uncertain(&self) -> bool {
        match self {
            Self::Independent(_) | Self::Unconditional { .. } => true,
            Self::Request { status: Some(status), .. } => status.is_success() || status.is_server_error() && !matches!(*status, StatusCode::NOT_IMPLEMENTED | StatusCode::HTTP_VERSION_NOT_SUPPORTED),
            Self::Request { source, .. } => !matches!(**source, SdkError::ConstructionFailure(_)),
            _ => false,
        }
    }

    pub(crate) fn beside(self, other: Self) -> Self { Self::Independent(nev![self, other]) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn released<T, E>(outcome: Result<T, E>, release: Result<(), StateFailure>, combine: impl FnOnce(E, StateFailure) -> E) -> Result<T, E>
where E: From<StateFailure> {
    match (outcome, release) {
        (Err(source), Err(release)) => Err(combine(source, release)),
        (Ok(_), Err(release)) => Err(release.into()),
        (outcome, Ok(())) => outcome,
    }
}
