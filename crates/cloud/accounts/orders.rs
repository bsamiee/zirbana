use core::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::comparison::{Comparison, Difference, SyncStatus};
use crate::errors::{ProviderError, Refusal};
use crate::operations::{Operation, gone};
use crate::resource::{ObjectReference, Observation, Owner, Ownership, Resource};
use crate::supplier::Supplier;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [GUARANTEES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guarantees {
    pub ownership: Ownership,
    pub idempotency: Idempotency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idempotency {
    Token { valid: Duration },
    Name,
    None,
}

impl Idempotency {
    pub fn repeats(self, elapsed: Duration) -> bool {
        match self {
            Self::Token { valid } => elapsed < valid,
            Self::Name => true,
            Self::None => false,
        }
    }
}

// --- [INTENTS]

#[derive(Debug, strum::EnumDiscriminants)]
#[strum_discriminants(name(Act), derive(Serialize, Deserialize), serde(rename_all = "camelCase"))]
pub enum Intent<'call, 'input, T: Resource> {
    Create(&'call T::Request<'input>),
    Adopt { id: &'call str, lost: Option<Uuid> },
    Release(&'call ObjectReference),
    Change { object: &'call ObjectReference, change: &'call T::Change<'input>, forced: Option<&'call T::Change<'input>> },
    Remove(&'call ObjectReference),
}

impl<T: Resource> Copy for Intent<'_, '_, T> {}

impl<T: Resource> Clone for Intent<'_, '_, T> {
    fn clone(&self) -> Self { *self }
}

impl<'call, T: Resource> Intent<'call, '_, T> {
    pub(crate) const fn id(self) -> Option<&'call str> {
        match self {
            Self::Create(_) => None,
            Self::Adopt { id, .. } => Some(id),
            Self::Release(object) | Self::Change { object, .. } | Self::Remove(object) => Some(object.identity.id.as_str()),
        }
    }

    pub(crate) const fn forced(self) -> Self {
        match self {
            Self::Change { object, forced: Some(change), .. } => Self::Change { object, change, forced: None },
            Self::Create(_) | Self::Adopt { .. } | Self::Release(_) | Self::Change { .. } | Self::Remove(_) => self,
        }
    }

    pub(crate) fn compare(&self, supplier: &dyn Supplier<T>, found: Option<&Observation<T>>, request: Uuid) -> Comparison {
        let absent = |status| Comparison::of(status, Difference::new("object", true, false));
        match (self, found) {
            (Self::Create(_), None) => absent(SyncStatus::OutOfSync),
            (Self::Adopt { .. } | Self::Change { .. }, None) => absent(SyncStatus::Refused(Refusal::Absent)),
            (Self::Create(_), Some(_)) | (Self::Release(_) | Self::Remove(_), None) => Comparison::default(),
            (Self::Adopt { lost, .. }, Some(found)) => Comparison::of(supplier.adoption(found, request, *lost), Difference::new("owner", Some(request), &found.owner)),
            (Self::Release(object), Some(found)) => {
                let is_ours = supplier.guarantees().ownership == Ownership::Writable && object.owner.is_some() && supplier.conflict(object, found).is_none();
                Comparison::of(if is_ours { SyncStatus::OutOfSync } else { SyncStatus::Synced }, Difference::new("owner", None::<Uuid>, &found.owner))
            }
            (Self::Change { object, change, .. }, Some(found)) => supplier.permitted(object, found, supplier.compare(found, change)),
            (Self::Remove(object), Some(found)) => supplier.permitted(object, found, Comparison::of(T::removal(found), Difference::new("object", Value::Null, T::remainder(found)))),
        }
    }

    pub(crate) async fn send(&self, supplier: &dyn Supplier<T>, found: Option<&Observation<T>>, request: Uuid) -> Result<Submission, ProviderError> {
        let sent = match (self, found) {
            (Self::Create(order), _) => {
                supplier.check(order)?;
                return supplier.create((*order).clone(), request).await;
            }
            (Self::Adopt { .. }, Some(found)) => supplier.mark(found, request).await,
            (Self::Release(_), Some(found)) => supplier.mark(found, Owner::NOBODY).await,
            (Self::Change { change, .. }, Some(found)) => supplier.apply(found, change, request).await,
            (Self::Remove(_), Some(found)) => gone(supplier.delete(found, request).await),
            (Self::Adopt { .. } | Self::Release(_) | Self::Change { .. } | Self::Remove(_), None) => Err(supplier.provider().refuse(self.id().unwrap_or(T::KIND), Refusal::Absent)),
        };
        sent.map(|operation| Submission { id: found.map(|found| found.identity.id.clone()), operation })
    }
}

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: Option<String>,
    pub operation: Operation,
}

impl Submission {
    pub fn new(id: impl Into<String>, operation: impl Into<Operation>) -> Self { Self { id: Some(id.into()), operation: operation.into() } }
}

impl From<Submission> for Operation {
    fn from(submission: Submission) -> Self { submission.operation }
}
