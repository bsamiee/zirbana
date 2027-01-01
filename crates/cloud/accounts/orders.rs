use core::time::Duration;
use std::borrow::Cow;

use futures::FutureExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::sleep;
use uuid::Uuid;

use crate::comparison::{Comparison, Difference, SyncStatus};
use crate::errors::{ProviderError, Refusal};
use crate::operations::{Operation, gone};
use crate::polling::Deadline;
use crate::provider::Provider;
use crate::resource::{Identity, NativeScope, ObjectReference, Observation, Owner, Ownership, Resource};
use crate::supplier::Supplier;

// --- [MODULES] -------------------------------------------------------------------------

mod reconciliation;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Journal<T: Resource> {
    type Error;

    fn save(&mut self, order: &Order) -> impl Future<Output = Result<(), Self::Error>>;
    fn intend(&mut self, order: &Order, _: Option<&Observation<T>>) -> impl Future<Output = Result<(), Self::Error>> { self.save(order) }
    fn time_left(&self) -> Duration { Duration::MAX }
    fn read<O>(&self, work: impl Future<Output = O>) -> impl Future<Output = Result<O, Self::Error>> { work.map(Ok) }
    fn send<O>(&self, work: impl Future<Output = O>) -> impl Future<Output = Result<O, Self::Error>> { self.read(work) }
    fn sleep(&mut self, pause: Duration, _: &str) -> impl Future<Output = Result<(), Self::Error>> { self.read(sleep(pause)) }
}

// --- [GUARANTEES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guarantees {
    pub ownership: Ownership = Ownership::Writable,
    pub idempotency: Idempotency = Idempotency::None,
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

impl<'call, T: Resource> Intent<'call, '_, T> {
    pub fn order(&self, id: Uuid) -> Result<Order, serde_json::Error> {
        let (immutable, change) = match self {
            Self::Create(_) | Self::Adopt { .. } => (None, None),
            Self::Release(object) | Self::Remove(object) => (Some(&object.identity.immutable), None),
            Self::Change { object, change, .. } => (Some(&object.identity.immutable), Some(*change)),
        };
        let digest = Uuid::new_v5(&Uuid::NAMESPACE_OID, &serde_json::to_vec(&(self.id(), immutable, change))?);
        Ok(Order { id, kind: Cow::Borrowed(T::KIND), act: self.into(), digest, stage: Stage::Unsent })
    }

    pub(crate) const fn id(self) -> Option<&'call str> {
        match self {
            Self::Create(_) => None,
            Self::Adopt { id, .. } => Some(id),
            Self::Release(object) | Self::Change { object, .. } | Self::Remove(object) => Some(object.identity.id.as_str()),
        }
    }

    pub(crate) fn compare(&self, supplier: &dyn Supplier<T>, found: Option<&Observation<T>>, request: Uuid) -> Comparison {
        let absent = |status| Comparison::of(status, Difference::new("object", true, false));
        match (self, found) {
            (Self::Create(_), None) => absent(SyncStatus::OutOfSync),
            (Self::Create(_), Some(found)) => Comparison { is_changing: !found.is_ready(), ..Comparison::default() },
            (Self::Adopt { .. } | Self::Change { .. }, None) => absent(SyncStatus::Refused(Refusal::Absent)),
            (Self::Release(_) | Self::Remove(_), None) => Comparison::default(),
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
            (Self::Create(order), _) => return supplier.create((*order).clone(), request).await,
            (Self::Adopt { .. }, Some(found)) => supplier.mark(found, request).await,
            (Self::Release(_), Some(found)) => supplier.mark(found, Owner::NOBODY).await,
            (Self::Change { change, .. }, Some(found)) => supplier.apply(found, change, request).await,
            (Self::Remove(_), Some(found)) => gone(supplier.delete(found, request).await),
            (Self::Adopt { .. } | Self::Release(_) | Self::Change { .. } | Self::Remove(_), None) => Err(supplier.provider().refuse(self.id().unwrap_or(T::KIND), Refusal::Absent)),
        };
        sent.map(|operation| Submission { id: found.map(|found| found.identity.id.clone()), operation })
    }

    const fn forced(self) -> Self {
        match self {
            Self::Change { object, forced: Some(change), .. } => Self::Change { object, change, forced: None },
            Self::Create(_) | Self::Adopt { .. } | Self::Release(_) | Self::Change { .. } | Self::Remove(_) => self,
        }
    }
}

impl<T: Resource> Copy for Intent<'_, '_, T> {}

impl<T: Resource> Clone for Intent<'_, '_, T> {
    fn clone(&self) -> Self { *self }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    pub id: Uuid,
    pub kind: Cow<'static, str>,
    pub act: Act,
    digest: Uuid,
    stage: Stage,
}

impl Order {
    pub fn has_same_ask(&self, other: &Self) -> bool { (&self.kind, self.act, self.digest) == (&other.kind, other.act, other.digest) }
    pub const fn is_open(&self) -> bool { self.dispatch().is_some() }
    pub fn sent(&self) -> Option<Timestamp> { if let Stage::Acquired { sent, .. } = &self.stage { *sent } else { self.dispatch().map(|dispatch| dispatch.at) } }

    pub fn shows_by(&self, propagation: Duration) -> Option<Timestamp> {
        let dispatch = self.dispatch().filter(|dispatch| !dispatch.is_overdue && self.operation().is_none())?;
        dispatch.at.checked_add(propagation).ok().filter(|shown| *shown > Timestamp::now())
    }

    pub const fn submission(&self) -> Option<&Submission> { if let Some(Reply::Accepted { submission, .. }) = self.reply() { Some(submission) } else { None } }
    pub const fn awaiting(&self) -> Option<&Awaiting> { if let Some(Reply::Accepted { awaiting: Some(awaiting), .. }) = self.reply() { Some(awaiting) } else { None } }
    pub const fn object(&self) -> Option<&ObjectReference> { if let Stage::Acquired { object, .. } = &self.stage { Some(object) } else { None } }
    pub fn failure(&self) -> Option<&str> { if let Stage::Acquired { failure, .. } = &self.stage { failure.as_deref() } else { None } }
    pub fn native_id(&self) -> Option<&str> { self.object().map(|object| object.identity.id.as_str()).or_else(|| self.submission()?.id.as_deref()) }

    pub fn claims<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool {
        let (ordered, scope) = self.place();
        (self.is_open() || self.object().is_some())
            && found.is_owned_by(self.id)
            && ordered == account
            && scope.is_none_or(|scope| scope.contains(provider, &found.location))
            && self.target().is_none_or(|identity| found.identity == *identity)
            && self.native_id().is_none_or(|id| found.identity.id.eq_ignore_ascii_case(id))
    }

    const fn dispatch(&self) -> Option<&Dispatch> { if let Stage::Sent(dispatch) = &self.stage { Some(dispatch) } else { None } }
    const fn reply(&self) -> Option<&Reply> { if let Stage::Sent(Dispatch { reply: Some(reply), .. }) = &self.stage { Some(reply) } else { None } }
    const fn is_unanswered(&self) -> bool { self.is_open() && self.reply().is_none() }
    fn is_forced(&self) -> bool { self.dispatch().is_some_and(|dispatch| dispatch.is_forced) }
    fn operation(&self) -> Option<&Operation> { self.submission().map(|submission| &submission.operation).filter(|operation| !operation.is_finished()) }
    fn target(&self) -> Option<&Identity> { self.dispatch().and_then(|dispatch| dispatch.target.as_ref()).or_else(|| self.object().map(|object| &object.identity)) }

    fn place(&self) -> (Option<&str>, Option<&NativeScope>) {
        let dispatched = self.dispatch().map(|dispatch| (dispatch.account.as_deref(), dispatch.scope.as_ref()));
        dispatched.or_else(|| self.object().map(|object| (object.account.as_deref(), object.scope.as_ref()))).unwrap_or_default()
    }

    fn reference<T: Resource>(&self, identity: Identity, owner: Option<Uuid>) -> ObjectReference {
        let (account, scope) = self.place();
        ObjectReference { account: account.map(str::to_owned), scope: scope.cloned(), ..ObjectReference::new::<T>(identity, owner) }
    }

    fn answer(&mut self, reply: Reply) {
        if let Stage::Sent(dispatch) = &mut self.stage {
            dispatch.reply = Some(reply)
        }
    }

    const fn expire(&mut self) {
        if let Stage::Sent(dispatch) = &mut self.stage {
            dispatch.is_overdue = true
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Awaiting {
    pub since: Timestamp,
    pub step: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Stage {
    Unsent,
    Sent(Dispatch),
    Acquired { sent: Option<Timestamp>, object: ObjectReference, failure: Option<String> },
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Dispatch {
    at: Timestamp,
    account: Option<String> = None,
    scope: Option<NativeScope> = None,
    target: Option<Identity> = None,
    differences: Vec<Difference> = Vec::new(),
    is_forced: bool = false,
    is_overdue: bool = false,
    reply: Option<Reply> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Reply {
    Refused { reason: String },
    Accepted { submission: Submission, awaiting: Option<Awaiting> },
}

// --- [OUTCOMES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence<'word> {
    Unknown,
    Object(&'word str),
    Nothing(&'word str),
}

#[derive(Debug)]
pub enum Conclusion<T> {
    Settled(Option<Observation<T>>),
    Refused(ProviderError),
    Failed(String),
    Awaiting(String),
    Unresolved(ProviderError),
    Unread(ProviderError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> Journal<T> for Deadline {
    type Error = ProviderError;

    async fn save(&mut self, _: &Order) -> Result<(), ProviderError> { Ok(()) }
    fn time_left(&self) -> Duration { self.left() }
    async fn read<O>(&self, work: impl Future<Output = O>) -> Result<O, ProviderError> { self.run(work).await.ok_or(ProviderError::TimedOut) }

    async fn sleep(&mut self, pause: Duration, _: &str) -> Result<(), ProviderError> {
        (pause < self.left()).ok_or(ProviderError::TimedOut)?;
        sleep(pause).await;
        Ok(())
    }
}
