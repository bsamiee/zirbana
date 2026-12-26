use core::error::Error;
use core::fmt::{self, Display};
use core::iter;

use object_store::path::Path;

use crate::{claim::Holder, store::Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StateFailure {
    #[error("{}`{environment}` is claimed {holder}", address.as_ref().map_or_default(|address| format!("{address} in ")))]
    Held { environment: String, address: Option<String>, holder: Box<Holder> },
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
    #[error("{store} cannot refuse a stale write, so it cannot keep state. Choose a store with conditional writes")]
    Unconditional { store: String },
    #[error(
        "{at} is damaged or in a format this version does not read. Nothing was changed. Continue with the version that wrote it, or restore all records of this environment from one copy. \
         Without either, begin with empty state, where `adopt` and `mark` take back what suppliers hold"
    )]
    Unread { at: String, source: Box<dyn Error + Send + Sync> },
    #[error("{at} was changed or removed outside this program. Restore it from a copy")]
    Altered { at: String, source: Option<Box<dyn Error + Send + Sync>> },
    #[error("the state key {0}")]
    Key(KeyFault),
    #[error("line {line} of the readers names no post-quantum age recipient. `age-keygen -y` prints the one of a key")]
    Reader { line: usize },
    #[error("could not seal state")]
    Sealing(#[source] Box<dyn Error + Send + Sync>),
    #[error("{}", display_store_error(_0))]
    Store(object_store::Error),
    #[error("could not write state as JSON")]
    Encode(#[from] serde_json::Error),
}

impl StateFailure {
    #[must_use]
    pub fn conflict(subject: &impl Display, reason: impl Display) -> Self { Self::Conflict { subject: subject.to_string(), reason: reason.to_string() } }

    pub(crate) fn altered(at: impl Display) -> Self { Self::Altered { at: at.to_string(), source: None } }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum KeyFault {
    #[display("is missing, and this state is sealed. Set the key of one of its readers")]
    Missing,
    #[display("is not among the readers. One of them can add its public key")]
    Excluded,
    #[display("is not among the new readers. Add its public key, or change the readers with a key that stays")]
    Departing,
    #[display("holds no post-quantum age identity on line {line}. `age-keygen -pq` prints one")]
    Unusable { line: usize },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn display_store_error(source: &object_store::Error) -> impl Display {
    fmt::from_fn(move |out| {
        let text = source.to_string();
        out.write_str(&text)?;
        let root = iter::successors(Some::<&dyn Error>(source), |&error| error.source()).last().map(ToString::to_string);
        root.filter(|root| !text.contains(root.as_str())).map_or(Ok(()), |root| write!(out, ": {root}"))
    })
}
