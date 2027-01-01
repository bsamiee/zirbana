use core::error::Error;
use core::fmt::{self, Display};
use core::iter;
use std::error::Report;
use std::io::{self, ErrorKind};

use object_store::RetryError;

use crate::scope::Holder;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StateFailure {
    #[error("{}`{partition}` is claimed {holder}", address.as_ref().map_or_default(|address| format!("{address} in ")))]
    Held { partition: String, address: Option<String>, holder: Box<Holder> },
    #[error("the claim on `{partition}` ended. It was released, or another holder took over")]
    Ended { partition: String },
    #[error("{subject} {reason}")]
    Conflict { subject: String, reason: String },
    #[error("the state of `{partition}` moved to {to}. Open it there")]
    Moved { partition: String, to: String },
    #[error("the state of `{partition}` is still moving from {from} {holder}. Run that move again there to finish it")]
    Arriving { partition: String, from: String, holder: Box<Holder> },
    #[error("{store} cannot refuse a stale write, so it cannot keep state. Choose a store with conditional writes")]
    Unconditional { store: String },
    #[error("{at} is damaged or in a format this version does not read. Nothing was changed. Continue with the version that wrote it, or restore all records of this partition from one copy")]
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
    pub fn conflict(subject: &impl Display, reason: impl Display) -> Self { Self::Conflict { subject: subject.to_string(), reason: reason.to_string() } }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Held { .. } | Self::Arriving { .. } => ErrorKind::ResourceBusy,
            Self::Ended { .. } => ErrorKind::Interrupted,
            Self::Key(KeyFault::Missing | KeyFault::Excluded) => ErrorKind::PermissionDenied,
            Self::Conflict { .. } | Self::Moved { .. } | Self::Reader { .. } | Self::Key(KeyFault::Departing | KeyFault::Unusable { .. }) => ErrorKind::InvalidInput,
            Self::Unread { .. } | Self::Altered { .. } | Self::Encode(_) => ErrorKind::InvalidData,
            Self::Unconditional { .. } => ErrorKind::Unsupported,
            Self::Sealing(_) => ErrorKind::Other,
            Self::Store(source) => answered(source),
        }
    }

    pub(crate) fn unclaimed(address: &impl Display) -> Self {
        let subject = Some(address.to_string()).filter(|address| !address.is_empty()).unwrap_or_else(|| "the partition as a whole".to_owned());
        Self::Conflict { subject, reason: "is outside the claimed addresses".to_owned() }
    }

    pub(crate) fn altered(at: impl Display) -> Self { Self::Altered { at: at.to_string(), source: None } }
    pub(crate) fn unread(at: impl Display, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self::Unread { at: at.to_string(), source: source.into() } }
}

impl From<object_store::Error> for StateFailure {
    fn from(source: object_store::Error) -> Self {
        match source {
            object_store::Error::NotImplemented { implementer, .. } => Self::Unconditional { store: implementer },
            source => Self::Store(source),
        }
    }
}

impl From<StateFailure> for io::Error {
    fn from(failure: StateFailure) -> Self { Self::new(failure.kind(), failure) }
}

#[derive(Debug, thiserror::Error)]
#[error("{failure}. The claim it worked under could not be released either")]
pub struct Unreleased<E> {
    pub failure: E,
    #[source]
    pub release: StateFailure,
}

impl From<Unreleased<Self>> for StateFailure {
    fn from(Unreleased { failure, release }: Unreleased<Self>) -> Self {
        tracing::warn!(error = %Report::new(release), "could not release the claim of a change that failed");
        failure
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

pub fn unless_held<T>(claimed: Result<T, StateFailure>) -> Result<Option<T>, StateFailure> {
    match claimed {
        Err(StateFailure::Held { .. }) => Ok(None),
        claimed => claimed.map(Some),
    }
}

fn answered(source: &object_store::Error) -> ErrorKind {
    match source {
        object_store::Error::NotFound { .. } => ErrorKind::NotFound,
        object_store::Error::PermissionDenied { .. } | object_store::Error::Unauthenticated { .. } => ErrorKind::PermissionDenied,
        object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. } | object_store::Error::NotModified { .. } => ErrorKind::ResourceBusy,
        object_store::Error::InvalidPath { .. } | object_store::Error::UnknownConfigurationKey { .. } => ErrorKind::InvalidInput,
        object_store::Error::NotSupported { .. } | object_store::Error::NotImplemented { .. } => ErrorKind::Unsupported,
        source => {
            let mut causes = iter::successors(Some::<&(dyn Error + 'static)>(source), |&cause| cause.source());
            match causes.find_map(|cause| cause.downcast_ref().and_then(RetryError::status)).map(|status| status.as_u16()) {
                Some(401 | 403) => ErrorKind::PermissionDenied,
                Some(408) => ErrorKind::TimedOut,
                Some(409 | 412 | 423 | 429) => ErrorKind::ResourceBusy,
                Some(400..500) => ErrorKind::InvalidInput,
                _ => ErrorKind::Other,
            }
        }
    }
}

fn display_store_error(source: &object_store::Error) -> impl Display {
    fmt::from_fn(move |out| {
        let text = source.to_string();
        out.write_str(&text)?;
        let root = iter::successors(Some::<&dyn Error>(source), |&error| error.source()).last().map(ToString::to_string);
        root.filter(|root| !text.contains(root.as_str())).map_or(Ok(()), |root| write!(out, ": {root}"))
    })
}
