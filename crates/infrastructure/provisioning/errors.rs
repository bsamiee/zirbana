use core::error::Error;
use core::fmt::{Debug, Display};
use core::iter;
use std::io::{self, ErrorKind};

use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;

use crate::record::Waiting;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait StepError<Address>: Error + From<ChangeError<Address>> {
    fn find_source<Cause: Error + 'static>(&self) -> Option<&Cause> { search_sources(self) }
    fn pending(&self) -> Option<&Pending> { self.find_source() }
    fn awaited(&self) -> Option<&str> { if let Some(Pending::Awaiting(reason)) = self.pending() { Some(reason) } else { None } }
    fn is_unrecorded(&self) -> bool { self.find_source::<LedgerError>().is_some() }

    fn with_cleanup(self, cleanup: Self) -> Self;
}

// --- [CAUSES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, thiserror::Error)]
pub enum Pending {
    #[error("the run stopped")]
    Stopped,
    #[error("its time limit passed{}", .0.as_ref().map_or_else(String::new, |reason| format!(" while it waited: {reason}")))]
    Expired(Option<String>),
    #[error("{0}")]
    Awaiting(String),
    #[error("nothing shows its result yet")]
    Unobserved,
    #[error("it may still be under way{}", until.map_or_else(String::new, |until| format!(", as its supplier has until {until} to show it")))]
    Underway { until: Option<Timestamp> },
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
    #[error("was rejected: {reason}")]
    Rejected { reason: String, waiting: Option<Waiting> },
    #[error("still has {}. Remove what earlier orders left, or adopt one object by its ID, before ordering again", .0.iter().format("; "))]
    Abandoned(Vec<AbandonedObject>),
    #[error("is past the point of no return. Run it again to finish it")]
    Irreversible,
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
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Stale | Self::Unfinished(_) => ErrorKind::ResourceBusy,
            Self::Unrecorded(source) => source.kind(),
            Self::Incomparable(_) => ErrorKind::InvalidData,
            Self::Abandoned(_) | Self::Invalid(_) | Self::Irreversible | Self::Open | Self::Rejected { .. } | Self::Unresolved(_) | Self::Unsupplied { .. } => ErrorKind::InvalidInput,
        }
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
    fn find_source<Cause: Error + 'static>(&self) -> Option<&Cause> {
        match self {
            Self::Change(change) => search_sources(change),
            Self::Effect(effect) => search_sources(effect),
            Self::Unrestored { failure, cleanup } => failure.find_source().or_else(|| cleanup.find_source()),
        }
    }

    fn pending(&self) -> Option<&Pending> {
        match self {
            Self::Change(_) | Self::Effect(_) => self.find_source(),
            Self::Unrestored { failure, cleanup } => failure.pending().max(cleanup.pending()),
        }
    }

    fn with_cleanup(self, cleanup: Self) -> Self { Self::Unrestored { failure: Box::new(self), cleanup: Box::new(cleanup) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn search_sources<Cause: Error + 'static>(error: &impl Error) -> Option<&Cause> { iter::successors(error.source(), |&cause| cause.source()).find_map(<dyn Error>::downcast_ref) }
