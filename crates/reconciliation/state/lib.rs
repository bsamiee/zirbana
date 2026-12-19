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
use zirbana_document::{Name, read};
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
    Independent(NEVec<Self>),
    #[error("{}", _0.iter().format("\n"))]
    Lost(NEVec<Lost>),
    #[error("cannot transfer data implicitly. {}", _0.iter().format("\n"))]
    Ownership(NEVec<String>),
    #[error("existing state or volume `{volume}` may hold data for `{instance}`. Move that data explicitly before creating a new instance")]
    Misplaced { volume: String, instance: Name },
    #[error("{at} holds no record this engine reads")]
    Unread { at: StateLocation, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{unit}` of backend `{backend}` is held since {} by {} on {}, running `{}` on engine {}", .holder.started, .holder.user, .holder.host, .holder.command, .holder.engine)]
    Held { backend: Name, unit: StateUnit, holder: Box<Holder> },
    #[error("existing object `{object}` in `{bucket}` belongs to a different remote state layout")]
    Occupied { bucket: String, object: String },
    #[error("remote state for `{unit}` of backend `{backend}` changed after this run read it")]
    Changed { backend: Name, unit: StateUnit },
    #[error("the remote state claim could not be released after opening failed: {release}")]
    Unreleased { source: Box<Self>, release: Box<Self> },
    #[error("`{bucket}` does not implement the conditional PutObject required for remote state")]
    Unconditional { bucket: String },
    #[error("`{variable}` is unset for state bucket `{bucket}`")]
    Setting { bucket: String, variable: &'static str },
    #[error("state history already holds revision {revision}")]
    Recorded { revision: Revision },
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
            StateError::Held { backend: _, unit: _, holder: _ } | StateError::Changed { backend: _, unit: _ } | StateError::Recorded { revision: _ } => Self::TempFail,
            StateError::Unreleased { source, release: _ } => source.as_ref().into(),
            StateError::Setting { bucket: _, variable: _ } => Self::Config,
            StateError::Answered { bucket: _, method: _, object: _, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ } => Self::NoPerm,
            StateError::Answered { bucket: _, method: _, object: _, status: StatusCode::NOT_FOUND, body: _ }
            | StateError::Occupied { .. }
            | StateError::History { .. }
            | StateError::Ownership(_)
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

fn decoded<T: Default + DeserializeOwned>(at: StateLocation, bytes: Option<&[u8]>) -> Result<T, StateError> {
    bytes.map(read).transpose().map(Option::unwrap_or_default).map_err(|source| StateError::Unread { at, source })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bucket;
mod environment;
mod file;
mod record;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bucket::{BucketCredentials, Holder, Lock, ObjectKind, Revision, Store, object};
pub use environment::{Allocation, DeploymentIdentity, EnvironmentLock, EnvironmentState, EnvironmentStore};
pub use file::{files, read_file, update};
pub use record::{CredentialKind, CredentialRequest, Instance, Lost, Ownership, Record, Replaced, ShareCredentials, assign_ports, draw, draw_credentials, draw_secrets};
