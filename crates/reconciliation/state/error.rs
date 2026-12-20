use core::fmt;
use std::error::Report;
use std::io;
use std::path::PathBuf;

use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStreamError;
use http::{Method, StatusCode};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::de::DeserializeOwned;
use sysexits::ExitCode;
use uuid::Uuid;
use zirbana_document::names::Name;
use zirbana_document::wire::read;

use crate::environment::StateBasis;
use crate::journal::OperationId;
use crate::record::{Lost, OwnershipConflict};
use crate::unit::{Holder, Revision, Scope};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
pub enum StateLocation {
    #[display("`{}`", _0.display())]
    File(PathBuf),
    #[display("`{object}` of `{bucket}`")]
    Object { bucket: String, object: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StateFailure {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("{}", _0.iter().format("\n"))]
    Lost(NEVec<Lost>),
    #[error("cannot transfer data implicitly. {}", _0.iter().format("\n"))]
    Ownership(NEVec<OwnershipConflict>),
    #[error("existing state or volume `{volume}` may hold data for `{instance}`. Move that data explicitly before creating a new instance")]
    Misplaced { volume: String, instance: Name },
    #[error("{at} holds no record this engine reads")]
    Unread { at: StateLocation, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{unit}` of backend `{backend}` is held {holder}")]
    Held { backend: Name, unit: Scope, holder: Box<Holder> },
    #[error("state claim {} is held{}", .at.display(), fmt::from_fn(|out| .holder.as_ref().map(|held| write!(out, " {held}")).transpose().map(|_| ())))]
    FileHeld { at: PathBuf, holder: Option<Box<Holder>> },
    #[error("existing object `{object}` in `{bucket}` belongs to a different remote state layout")]
    Occupied { bucket: String, object: String },
    #[error("legacy history object `{object}` has an invalid timestamp")]
    LegacyHistory { object: String, source: jiff::Error },
    #[error("legacy environment has retained records without its current state at {at}")]
    LegacyStateMissing { at: StateLocation },
    #[error("publication of imported state at {at} is uncertain and its original claim remains held")]
    ImportUnconfirmed { at: StateLocation, source: Box<Self> },
    #[error("remote state for `{unit}` of backend `{backend}` changed after this run read it")]
    Changed { backend: Name, unit: Scope },
    #[error("environment state changed from {expected} to {actual} after planning")]
    Stale { expected: StateBasis, actual: StateBasis },
    #[error("cannot record {id}: {issue}")]
    Operation { id: Box<OperationId>, issue: JournalConflict },
    #[error("the state claim could not be released after the operation failed: {}", Report::new(release.as_ref()))]
    Unreleased { source: Box<Self>, release: Box<Self> },
    #[error("`{bucket}` does not implement the conditional PutObject required for remote state")]
    Unconditional { bucket: String },
    #[error("`{variable}` is unset for state bucket `{bucket}`")]
    Setting { bucket: String, variable: String },
    #[error("release {revision} requires a matching pending deployment")]
    PendingRelease { revision: Revision },
    #[error("state history already holds revision {revision}")]
    Recorded { revision: Revision },
    #[error("revision {revision} is missing from {at}")]
    MissingRevision { at: StateLocation, revision: Revision },
    #[error("revision {revision} names a different state snapshot at {at}")]
    HistoryIdentity { at: StateLocation, revision: Revision },
    #[error("a committed history link in `{bucket}` does not resolve to `{object}`")]
    History { bucket: String, object: String },
    #[error("`{bucket}` answered a write or read of `{object}` with no `ETag`")]
    Untagged { bucket: String, object: String },
    #[error("`{bucket}` answered {status} to `{method} {object}`: {body}")]
    Answered { bucket: String, method: Method, object: String, status: StatusCode, body: String, source: Box<SdkError<aws_sdk_s3::Error, HttpResponse>> },
    #[error("`{method} {object}` of `{bucket}` failed")]
    Exchanged { bucket: String, method: Method, object: String, source: Box<SdkError<aws_sdk_s3::Error, HttpResponse>> },
    #[error("the answer to `GET {object}` of `{bucket}` broke off before its end")]
    Broken { bucket: String, object: String, source: ByteStreamError },
    #[error("`{object}` is not sealed to the root key")]
    Sealed { object: String, source: age::DecryptError },
    #[error("state key input contains no age identity")]
    EmptyKey,
    #[error("state key input contains an invalid age identity on line {line}")]
    InvalidKey { line: usize },
    #[error("could not seal an object to the root key")]
    Seal(#[from] age::EncryptError),
    #[error("could not encode the state record")]
    Encode(#[from] serde_json::Error),
    #[error("state file task was interrupted")]
    FileTask(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl StateFailure {
    pub(crate) fn write_uncertain(&self) -> bool {
        match self {
            Self::Independent(_) | Self::Untagged { .. } | Self::ImportUnconfirmed { .. } => true,
            Self::Unreleased { source, .. } => source.write_uncertain(),
            Self::Answered { status, .. } => status.is_server_error() && !matches!(*status, StatusCode::NOT_IMPLEMENTED | StatusCode::HTTP_VERSION_NOT_SUPPORTED),
            Self::Exchanged { source, .. } => !matches!(**source, SdkError::ConstructionFailure(_) | SdkError::ServiceError(_)),
            _ => false,
        }
    }

    pub(crate) fn unreleased(source: Self, release: Self) -> Self { Self::Unreleased { source: Box::new(source), release: Box::new(release) } }
}

pub(crate) fn released<T, E>(outcome: Result<T, E>, release: Result<(), StateFailure>, combine: impl FnOnce(E, StateFailure) -> E) -> Result<T, E>
where E: From<StateFailure> {
    match (outcome, release) {
        (Err(source), Err(release)) => Err(combine(source, release)),
        (Ok(_), Err(release)) => Err(release.into()),
        (outcome, Ok(())) => outcome,
    }
}

impl From<&StateFailure> for ExitCode {
    fn from(value: &StateFailure) -> Self {
        match value {
            StateFailure::Independent(failures) => failures.first().into(),
            StateFailure::Held { .. }
            | StateFailure::Changed { .. }
            | StateFailure::Stale { .. }
            | StateFailure::FileHeld { .. }
            | StateFailure::Recorded { .. }
            | StateFailure::PendingRelease { .. }
            | StateFailure::Answered { status: StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED, .. } => Self::TempFail,
            StateFailure::Unreleased { source, .. } | StateFailure::ImportUnconfirmed { source, .. } => source.as_ref().into(),
            StateFailure::Setting { .. } | StateFailure::EmptyKey | StateFailure::InvalidKey { .. } => Self::Config,
            StateFailure::Answered { status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, .. } => Self::NoPerm,
            StateFailure::Answered { status: StatusCode::NOT_FOUND, .. }
            | StateFailure::Occupied { .. }
            | StateFailure::LegacyHistory { .. }
            | StateFailure::LegacyStateMissing { .. }
            | StateFailure::HistoryIdentity { .. }
            | StateFailure::History { .. }
            | StateFailure::MissingRevision { .. }
            | StateFailure::Ownership(_)
            | StateFailure::Operation { .. }
            | StateFailure::Misplaced { .. }
            | StateFailure::Lost(_)
            | StateFailure::Unread { .. }
            | StateFailure::Unconditional { .. }
            | StateFailure::Sealed { .. } => Self::DataErr,
            StateFailure::Answered { .. } | StateFailure::Broken { .. } => Self::Unavailable,
            StateFailure::Exchanged { source, .. } => match **source {
                SdkError::ConstructionFailure(_) => Self::Software,
                SdkError::ResponseError(_) => Self::Protocol,
                _ => Self::Unavailable,
            },
            StateFailure::Untagged { .. } => Self::Protocol,
            StateFailure::Seal(_) | StateFailure::Encode(_) | StateFailure::FileTask(_) => Self::Software,
            StateFailure::Io(source) => source.kind().into(),
        }
    }
}

pub(crate) fn decoded<T: DeserializeOwned>(at: impl FnOnce() -> StateLocation, bytes: Option<&[u8]>) -> Result<Option<T>, StateFailure> {
    bytes.map(read).transpose().map_err(|source| StateFailure::Unread { at: at(), source })
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum JournalConflict {
    #[error("the operation has no persisted intent")]
    Missing,
    #[error("recover pending request {request} for {prior} before changing this resource")]
    Pending { request: Uuid, prior: Box<OperationId> },
    #[error("the revision identifier was already used with a different start time")]
    Revision,
    #[error("the operation was accepted for a different machine")]
    Placement,
    #[error("the receipt conflicts with the recorded evidence or the operation target")]
    Receipt,
    #[error("the result conflicts with a previous completion or lacks native evidence")]
    Outcome,
}
