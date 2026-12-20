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
use crate::address::StateUnit;

use crate::bucket::{Holder, Revision};
use crate::environment::StateBasis;
use crate::journal::OperationId;
use crate::record::{Lost, OwnershipConflict};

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
pub enum StateError {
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
    #[error("`{unit}` of backend `{backend}` is held since {} by {} on {}, running `{}` on engine {}", .holder.started, .holder.user, .holder.host, .holder.command, .holder.engine)]
    Held { backend: Name, unit: StateUnit, holder: Box<Holder> },
    #[error("existing object `{object}` in `{bucket}` belongs to a different remote state layout")]
    Occupied { bucket: String, object: String },
    #[error("legacy history object `{object}` has an invalid timestamp")]
    LegacyHistory { object: String, source: jiff::Error },
    #[error("legacy environment has retained records without its current state at {at}")]
    LegacyStateMissing { at: StateLocation },
    #[error("remote state for `{unit}` of backend `{backend}` changed after this run read it")]
    Changed { backend: Name, unit: StateUnit },
    #[error("environment state changed from {expected} to {actual} after planning")]
    Stale { expected: StateBasis, actual: StateBasis },
    #[error("the state snapshot belongs to a different environment claim")]
    ClaimScope,
    #[error("state write was based on generation {actual:?}, where this claim holds {expected:?}")]
    StaleWrite { expected: Option<Uuid>, actual: Option<Uuid> },
    #[error("state write {attempted} was interrupted. Release the claim and reopen it before making another change")]
    Unsettled { attempted: StateBasis },
    #[error("cannot record {id}: {issue}")]
    Operation { id: Box<OperationId>, issue: JournalConflict },
    #[error("the remote state claim could not be released after the operation failed: {release}")]
    Unreleased { source: Box<Self>, release: Box<Self> },
    #[error("`{bucket}` does not implement the conditional PutObject required for remote state")]
    Unconditional { bucket: String },
    #[error("`{variable}` is unset for state bucket `{bucket}`")]
    Setting { bucket: String, variable: String },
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
    Answered { bucket: String, method: Method, object: String, status: StatusCode, body: String },
    #[error("`{method} {object}` of `{bucket}` failed")]
    Exchanged { bucket: String, method: Method, object: String, source: Box<SdkError<aws_sdk_s3::Error, HttpResponse>> },
    #[error("the answer to `GET {object}` of `{bucket}` broke off before its end")]
    Broken { bucket: String, object: String, source: ByteStreamError },
    #[error("`{object}` is not sealed to the root key")]
    Sealed { object: String, source: age::DecryptError },
    #[error("`{object}` holds no base64 ciphertext")]
    Ciphertext { object: String, source: base64::DecodeError },
    #[error("could not seal an object to the root key")]
    Seal(#[from] age::EncryptError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<&StateError> for ExitCode {
    fn from(value: &StateError) -> Self {
        match value {
            StateError::Independent(failures) => failures.first().into(),
            StateError::Held { .. } | StateError::Changed { .. } | StateError::Stale { .. } | StateError::StaleWrite { .. } | StateError::Unsettled { .. } | StateError::Recorded { .. } =>
                Self::TempFail,
            StateError::Unreleased { source, release: _ } => source.as_ref().into(),
            StateError::Setting { bucket: _, variable: _ } => Self::Config,
            StateError::Answered { bucket: _, method: _, object: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
            StateError::Answered { bucket: _, method: _, object: _, status: StatusCode::NOT_FOUND, body: _ }
            | StateError::Occupied { .. }
            | StateError::LegacyHistory { .. }
            | StateError::LegacyStateMissing { .. }
            | StateError::HistoryIdentity { .. }
            | StateError::History { .. }
            | StateError::MissingRevision { .. }
            | StateError::ClaimScope
            | StateError::Ownership(_)
            | StateError::Operation { .. }
            | StateError::Misplaced { .. }
            | StateError::Lost(_)
            | StateError::Unread { at: _, source: _ }
            | StateError::Unconditional { bucket: _ }
            | StateError::Sealed { object: _, source: _ } => Self::DataErr,
            StateError::Answered { bucket: _, method: _, object: _, status: _, body: _ } | StateError::Broken { bucket: _, object: _, source: _ } => Self::Unavailable,
            StateError::Exchanged { bucket: _, method: _, object: _, source } => match **source {
                SdkError::ConstructionFailure(_) => Self::Software,
                SdkError::ResponseError(_) => Self::Protocol,
                _ => Self::Unavailable,
            },
            StateError::Untagged { bucket: _, object: _ } | StateError::Ciphertext { object: _, source: _ } => Self::Protocol,
            StateError::Seal(_) => Self::Software,
            StateError::Io(source) => source.kind().into(),
        }
    }
}

pub(crate) fn decoded<T: DeserializeOwned>(at: impl FnOnce() -> StateLocation, bytes: Option<&[u8]>) -> Result<Option<T>, StateError> {
    bytes.map(read).transpose().map_err(|source| StateError::Unread { at: at(), source })
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum JournalConflict {
    #[error("the operation has no persisted intent")]
    Missing,
    #[error("recover pending request {request} for {prior} before changing this resource")]
    Pending { request: Uuid, prior: Box<OperationId> },
    #[error("the operation was accepted for a different machine")]
    Placement,
    #[error("the receipt conflicts with the recorded evidence or the operation target")]
    Receipt,
    #[error("the result conflicts with a previous completion or lacks native evidence")]
    Outcome,
}
