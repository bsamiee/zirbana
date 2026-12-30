use core::error::Error;
use core::fmt::{Debug, Display};
use core::iter;
use std::error::Report;
use std::io::{self, ErrorKind};

use itertools::Itertools;
use uuid::Uuid;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CAUSES]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Pending {
    #[error("the run stopped")]
    Stopped,
    #[error("its time limit passed")]
    Expired,
    #[error("nothing shows its result yet")]
    Unobserved,
    #[error("it may still be under way")]
    Underway,
    #[error("{0}")]
    Awaiting(String),
}

#[derive(Debug, derive_more::Deref, derive_more::From, thiserror::Error)]
#[error("its ledger did not take the change")]
pub struct LedgerError(#[source] io::Error);

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{id} of request {request}{}", failure.as_ref().map_or_else(String::new, |failure| format!(", which failed: {failure}")))]
pub struct AbandonedObject {
    pub request: Uuid,
    pub id: String,
    pub failure: Option<String>,
}

// --- [FAILURES]

pub trait StepError<Address>: Error + From<ChangeError<Address>> {
    fn pending(&self) -> Option<&Pending> { iter::successors(self.source(), |&cause| cause.source()).find_map(<dyn Error>::downcast_ref) }

    fn is_unrecorded(&self) -> bool { iter::successors(self.source(), |&cause| cause.source()).any(<dyn Error>::is::<LedgerError>) }

    #[must_use]
    fn with_cleanup(self, cleanup: Self) -> Self;
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("changed after the plan was made")]
    Stale,
    #[error("has another request that is unfinished. Finish or settle it first")]
    Open,
    #[error("is unfinished")]
    Unfinished(#[source] Pending),
    #[error("has an unknown outcome: {0}. Settle the request as absent, or name its object, before ordering again")]
    Unresolved(String),
    #[error("was rejected: {0}")]
    Rejected(String),
    #[error("still has {}. Remove what earlier orders left, or adopt one object by its ID, before ordering again", .0.iter().format("; "))]
    Abandoned(Vec<AbandonedObject>),
    #[error("is past the point of no return. Run it again to finish it")]
    Irreversible,
    #[error("could not be undone after it failed: {}", Report::new(cleanup))]
    Unrestored {
        #[source]
        failure: Box<Self>,
        cleanup: Box<Self>,
    },
    #[error("cannot be performed: {0}")]
    Invalid(String),
    #[error("could not record its progress")]
    Unrecorded(#[source] LedgerError),
    #[error("reads what {producer} supplies, and it supplies nothing")]
    Unsupplied { producer: String },
    #[error("has fields that cannot be compared with what was reviewed or sent")]
    Incomparable(#[source] Box<dyn Error + Send + Sync>),
}

impl Fault {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Stale | Self::Unfinished(_) => ErrorKind::ResourceBusy,
            Self::Unrestored { failure, .. } => failure.kind(),
            Self::Unrecorded(source) => source.kind(),
            Self::Incomparable(_) => ErrorKind::InvalidData,
            Self::Abandoned(_) | Self::Invalid(_) | Self::Irreversible | Self::Open | Self::Rejected(_) | Self::Unresolved(_) | Self::Unsupplied { .. } => ErrorKind::InvalidInput,
        }
    }

    fn causes(&self) -> impl Iterator<Item = &(dyn Error + 'static)> {
        let cleanup = if let Self::Unrestored { cleanup, .. } = self { cleanup.source() } else { None };
        let chain = |first| iter::successors(first, |&cause: &&(dyn Error + 'static)| cause.source());
        chain(self.source()).chain(chain(cleanup))
    }
}

#[derive(Debug, derive_more::Display)]
#[display("{address} {fault}{}", request.map_or_else(String::new, |request| format!(" (request {request})")))]
pub struct ChangeError<Address> {
    pub address: Address,
    pub request: Option<Uuid>,
    pub fault: Fault,
}

impl<Address: Debug + Display> Error for ChangeError<Address> {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.fault.source() }
}

impl<Address: Debug + Display> StepError<Address> for ChangeError<Address> {
    fn pending(&self) -> Option<&Pending> { self.fault.causes().find_map(<dyn Error>::downcast_ref) }

    fn is_unrecorded(&self) -> bool { self.fault.causes().any(<dyn Error>::is::<LedgerError>) }

    fn with_cleanup(self, cleanup: Self) -> Self { Self { fault: Fault::Unrestored { failure: Box::new(self.fault), cleanup: Box::new(cleanup.fault) }, ..self } }
}

#[derive(Debug, thiserror::Error)]
pub enum Failure<Address, E> {
    #[error(transparent)]
    Change(#[from] ChangeError<Address>),
    #[error(transparent)]
    Effect(E),
    #[error("{failure}, and could not be undone: {cleanup}")]
    Unrestored { failure: Box<Self>, cleanup: Box<Self> },
}

impl<Address: Debug + Display + 'static, E: Error + 'static> StepError<Address> for Failure<Address, E> {
    fn pending(&self) -> Option<&Pending> {
        match self {
            Self::Change(change) => change.pending(),
            Self::Effect(_) => None,
            Self::Unrestored { failure, cleanup } => failure.pending().or_else(|| cleanup.pending()),
        }
    }

    fn is_unrecorded(&self) -> bool {
        match self {
            Self::Change(change) => change.is_unrecorded(),
            Self::Effect(_) => false,
            Self::Unrestored { failure, cleanup } => failure.is_unrecorded() || cleanup.is_unrecorded(),
        }
    }

    fn with_cleanup(self, cleanup: Self) -> Self { Self::Unrestored { failure: Box::new(self), cleanup: Box::new(cleanup) } }
}
