use std::io;
use std::path::PathBuf;

use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStreamError;
use http::{Method, StatusCode};
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use zirbana_document::Name;
use zirbana_plan::StateUnit;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum StateLocation {
    #[display("`{}`", _0.display())]
    File(PathBuf),
    #[display("`{object}` of `{bucket}`")]
    Object { bucket: String, object: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("{}", _0.iter().format("\n"))]
    Lost(NEVec<Lost>),
    #[error("{at} holds no record this engine reads")]
    Unread { at: StateLocation, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{unit}` of backend `{backend}` is held since {} by {} on {}, running `{}` on engine {}", .holder.started, .holder.user, .holder.host, .holder.command, .holder.engine)]
    Held { backend: Name, unit: StateUnit, holder: Box<Holder> },
    #[error("the lock of `{unit}` of backend `{backend}` is no longer the one this run wrote or read, so it is left in place")]
    Changed { backend: Name, unit: StateUnit },
    #[error("`{bucket}` answered 501 to a write under `If-None-Match: *`, so it holds no lock of a unit")]
    Unconditional { bucket: String },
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
    #[error("could not seal an object to the root key")]
    Seal(#[from] age::EncryptError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<&StateError> for ExitCode {
    fn from(value: &StateError) -> Self {
        match value {
            StateError::Held { backend: _, unit: _, holder: _ } | StateError::Changed { backend: _, unit: _ } => Self::TempFail,
            StateError::Answered { bucket: _, method: _, object: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
            StateError::Answered { bucket: _, method: _, object: _, status: StatusCode::NOT_FOUND, body: _ }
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
            StateError::Untagged { bucket: _, object: _ } => Self::Protocol,
            StateError::Seal(_) => Self::Software,
            StateError::Io(source) => source.kind().into(),
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bucket;
mod file;
mod record;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bucket::{Holder, Lock, ObjectKind, Store, bucket, checked, listed, locked, object, opened, reached, released, sealed, unlocked};
pub use file::{files, updated};
pub use record::{CredentialKind, CredentialRequest, Instance, Lost, Record, Replaced, ShareCredentials, drawn, ported, shared};
