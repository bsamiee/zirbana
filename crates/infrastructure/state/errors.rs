use core::error::Error;
use core::fmt::Display;

use object_store::path::Path;

use crate::claim::Holder;
use crate::store::Store;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StateFailure {
    #[error("{address} in `{environment}` is claimed {holder}")]
    Held { environment: String, address: String, holder: Box<Holder> },
    #[error("the claim on `{environment}` ended. It was released, or another holder took over")]
    Ended { environment: String },
    #[error("{address} in `{environment}` changed after the plan was made")]
    Changed { environment: String, address: String },
    #[error("{subject} {reason}")]
    Conflict { subject: String, reason: String },
    #[error("the state of `{environment}` moved to {to}. Open it there")]
    Moved { environment: String, to: String },
    #[error("the state of `{environment}` is still moving from {from} {holder}. Run that move again there to finish it")]
    Arriving { environment: String, from: String, holder: Box<Holder> },
    #[error("{store} writes without checking the stated condition, so it cannot hold a claim")]
    Unconditional { store: String },
    #[error("{at} is damaged or in a format this version does not read. Nothing was changed. Continue with the version that wrote it, or restore all records of this environment from one copy")]
    Unread { at: String, source: Box<dyn Error + Send + Sync> },
    #[error("the state key {reason}")]
    Key { reason: String },
    #[error("{0}")]
    Store(object_store::Error),
    #[error("could not write state as JSON")]
    Encode(#[from] serde_json::Error),
}

impl StateFailure {
    #[must_use]
    pub fn conflict(subject: &impl Display, reason: impl Display) -> Self { Self::Conflict { subject: subject.to_string(), reason: reason.to_string() } }

    pub(crate) fn key(reason: impl Display) -> Self { Self::Key { reason: reason.to_string() } }

    pub(crate) fn unread(store: &dyn Store, key: &Path, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self::Unread { at: format!("`{key}` of {store}"), source: source.into() } }
}

impl From<object_store::Error> for StateFailure {
    fn from(source: object_store::Error) -> Self {
        match source {
            object_store::Error::NotImplemented { implementer, .. } => Self::Unconditional { store: implementer },
            source => Self::Store(source),
        }
    }
}
