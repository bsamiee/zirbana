use core::error::Error;
use core::fmt::{Debug, Display};
use core::iter;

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

#[derive(Debug, thiserror::Error)]
pub enum Unusable {
    #[error("nothing supplied it")]
    Missing,
    #[error("it was supplied with another visibility than declared")]
    Visibility,
    #[error("it was read as another type than declared")]
    Type,
    #[error(transparent)]
    Malformed(Box<dyn Error + Send + Sync>),
}

// --- [FAILURES]

pub trait StepError<Address>: Error + From<ChangeError<Address>> {
    fn is_stopped(&self) -> bool { iter::successors(self.source(), |&cause| cause.source()).any(|cause| cause.downcast_ref() == Some(&Pending::Stopped)) }
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("changed after the plan was made")]
    Stale,
    #[error("has another order that may exist at its supplier. Finish or settle it first")]
    Open,
    #[error("is unfinished")]
    Unfinished(#[source] Pending),
    #[error("has an unknown outcome: {0}. Settle the request as absent, or name its object, before ordering again")]
    Unresolved(String),
    #[error("was rejected: {0}")]
    Rejected(String),
    #[error("could not record its progress")]
    Unrecorded(#[source] Box<dyn Error + Send + Sync>),
    #[error("has no usable `{name}`")]
    Unusable { name: String, source: Unusable },
}

impl Fault {
    pub(crate) fn malformed(name: &str, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self::Unusable { name: name.to_owned(), source: Unusable::Malformed(source.into()) } }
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

impl<Address: Debug + Display> StepError<Address> for ChangeError<Address> {}

#[derive(Debug, thiserror::Error)]
pub enum Failure<Address, E> {
    #[error(transparent)]
    Change(#[from] ChangeError<Address>),
    #[error(transparent)]
    Effect(E),
}

impl<Address: Debug + Display + 'static, E: Error + 'static> StepError<Address> for Failure<Address, E> {}
