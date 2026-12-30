use core::{convert::identity, iter, mem, time::Duration};
use std::{borrow::Cow, error::Report};

use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::reconciliation::{Conclusion, Intent, Journal, Order, Reconciliation};
use zirbana_accounts::{Identity, Lookup, ObjectReference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus, is_same};

use crate::errors::{AbandonedObject, ChangeError, Failure, Fault, Pending};
use crate::execution::{Step, boxed};
use crate::graph::Action;
use crate::record::{Awaited, Orders, Record, Request};
use crate::resources::Resources;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Native = Resource + Serialize where for<'input> <Self as Resource>::Change<'input>: Serialize;

// --- [ORIGINS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin<'input> {
    Create,
    Adopt { id: &'input str, owner: Option<Uuid> },
    Existing(&'input str),
}

impl<'input> Origin<'input> {
    #[must_use]
    pub const fn id(self) -> Option<&'input str> {
        match self {
            Self::Create => None,
            Self::Adopt { id, .. } | Self::Existing(id) => Some(id),
        }
    }

    fn accepts<T>(self, provider: Provider, found: &Observation<T>) -> bool {
        self.id().map_or(found.failure.is_none(), |id| [&found.identity.id, &found.identity.immutable].into_iter().any(|native| is_same(provider, native, id)))
    }
}

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Effect {
    Create,
    Adopt(String),
    Release(Identity),
    Change(Identity, Uuid),
    Remove(Identity),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    kind: Cow<'static, str>,
    effect: Effect,
}

impl Ask {
    fn new<T: Native>(intent: &Intent<'_, '_, T>) -> Result<Self, serde_json::Error> {
        let effect = match intent {
            Intent::Create(_) => Effect::Create,
            Intent::Adopt { id, .. } => Effect::Adopt((*id).to_owned()),
            Intent::Release(object) => Effect::Release(object.identity.clone()),
            Intent::Change { object, change, .. } => Effect::Change(object.identity.clone(), Uuid::new_v5(&Uuid::NAMESPACE_OID, &serde_json::to_vec(change)?)),
            Intent::Remove(object) => Effect::Remove(object.identity.clone()),
        };
        Ok(Self { kind: Cow::Borrowed(T::KIND), effect })
    }

    const fn acquires(&self) -> bool { matches!(self.effect, Effect::Create | Effect::Adopt(_)) }

    const fn adopts(&self) -> bool { matches!(self.effect, Effect::Adopt(_)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Answer {
    Settled,
    Object(ObjectReference),
    Failed { object: ObjectReference, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderRecord {
    ask: Ask,
    order: Order,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<Answer>,
}

impl OrderRecord {
    pub(crate) const fn is_sent(&self) -> bool { self.order.is_sent() || self.ask.acquires() }

    pub(crate) const fn is_answered(&self) -> bool { self.answer.is_some() }

    const fn object(&self) -> Option<&ObjectReference> {
        match &self.answer {
            Some(Answer::Object(object) | Answer::Failed { object, .. }) => Some(object),
            Some(Answer::Settled) | None => None,
        }
    }

    fn failure(&self) -> Option<&str> { if let Some(Answer::Failed { reason, .. }) = &self.answer { Some(reason) } else { None } }

    fn claims<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool {
        let is_acquired = |object: &ObjectReference| object.owner.is_some_and(|owner| found.is_owned_by(owner)) && object.account.as_deref() == account && object.matches(provider, account, found);
        self.object().is_some_and(is_acquired) || self.order.claims(provider, account, found)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Calls {
    next: usize,
    underway: Option<(usize, Ask)>,
    identified: Option<String>,
}

impl Calls {
    pub(crate) fn restart(&mut self) { (self.next, self.underway) = (0, None); }

    pub(crate) const fn is_underway(&self) -> bool { self.underway.is_some() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> From<ProviderError> for Failure<Address, ProviderError> {
    fn from(error: ProviderError) -> Self { Self::Effect(error) }
}

// --- [ACQUISITIONS]

impl<R: Resources, E> Step<'_, R, E> {
    pub fn identify(&mut self, object: &str) { self.calls.identified = Some(object.to_owned()); }

    #[must_use]
    pub fn has_created<T: Resource>(&self) -> bool {
        let creation = Ask { kind: Cow::Borrowed(T::KIND), effect: Effect::Create };
        self.request.orders.0.iter().any(|record| record.ask == creation && record.order.is_sent())
    }

    pub async fn obtain<T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        origin: Origin<'_>,
        current: Option<ObjectReference>,
        create: impl AsyncFnOnce(&mut Self) -> Result<(ObjectReference, Observation<T>), E>,
    ) -> Result<(ObjectReference, Observation<T>), E>
    where
        E: From<Failure<R::Address, ProviderError>>,
        for<'outputs> &'outputs ObjectReference: TryFrom<&'outputs R::Outputs>,
    {
        match self.take_over(supplier, origin, current).await? {
            Some(taken) => Ok(taken),
            None => create(self).await,
        }
    }

    async fn take_over<T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        origin: Origin<'_>,
        current: Option<ObjectReference>,
    ) -> Result<Option<(ObjectReference, Observation<T>)>, Failure<R::Address, ProviderError>>
    where
        for<'outputs> &'outputs ObjectReference: TryFrom<&'outputs R::Outputs>,
    {
        let managed = self.current().and_then(|outputs| <&ObjectReference>::try_from(&outputs.values).ok()).filter(|object| object.owner.is_some()).cloned();
        let held = match current {
            Some(current) => Some(self.held(supplier, current).await?),
            None => None,
        };
        let left = self.left_behind(supplier, origin, held.is_some() || managed.is_some()).await?;
        Ok(match (held, origin) {
            (Some(held), _) => Some(held),
            (None, Origin::Existing(id)) => {
                (!self.has_created::<T>()).ok_or_else(|| self.refused(Fault::Unresolved(format!("the request ordered an object, and its declaration now names {id}"))))?;
                let former = match (managed, left) {
                    (None, Some((owner, object))) => Some(self.bounded(supplier.record(&object, Some(owner))).await??),
                    (managed, _) => managed,
                };
                if let Some(former) = former {
                    self.release(supplier, &former).await?;
                }
                let found = self.bounded(supplier.read(Lookup::Id(id))).await??.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent))?;
                Some((self.bounded(supplier.record(&found, None)).await??, found))
            }
            (None, Origin::Adopt { id, owner }) => {
                let former = left.map(|(former, _)| former);
                let adopted = self.adopt(supplier, id, owner.or(former)).await?;
                self.record.abandoned.retain(|request| Some(request.id) != former);
                Some(adopted)
            }
            (None, Origin::Create) => match left {
                Some((owner, found)) => {
                    let object = self.bounded(supplier.record(&found, Some(owner))).await??;
                    self.take_back(owner);
                    Some((object, found))
                }
                None => None,
            },
        })
    }

    async fn held<T: Native>(&mut self, supplier: &dyn Supplier<T>, current: ObjectReference) -> Result<(ObjectReference, Observation<T>), Failure<R::Address, ProviderError>> {
        let found = self.bounded(supplier.require(&current)).await??;
        let is_current = |object: &ObjectReference| current.owner.is_some() && object.is_of::<T>() && found.is(supplier.provider(), &object.identity);
        self.record.abandoned.retain(|request| !request.object().is_some_and(is_current));
        Ok((ObjectReference { identity: found.identity.clone(), ..current }, found))
    }

    async fn left_behind<T: Native>(&mut self, supplier: &dyn Supplier<T>, origin: Origin<'_>, is_held: bool) -> Result<Option<(Uuid, Observation<T>)>, Failure<R::Address, ProviderError>> {
        let mut left = self.abandoned(supplier).await?;
        left.retain(|(_, found)| T::removal(found) != SyncStatus::Synced);
        let is_free = |owner| match origin {
            Origin::Create => !is_held && !self.record.has_adopted(owner),
            Origin::Adopt { .. } => true,
            Origin::Existing(_) => !is_held,
        };
        match left.as_slice() {
            [] => Ok(None),
            [(owner, found)] if is_free(*owner) && origin.accepts(supplier.provider(), found) => Ok(left.pop()),
            _ => {
                let objects = left.into_iter().map(|(request, found)| AbandonedObject { request, id: found.identity.id, failure: found.failure });
                Err(self.refused(Fault::Abandoned(objects.collect())).into())
            }
        }
    }

    fn take_back(&mut self, owner: Uuid) {
        let taken = self.record.abandoned.extract_if(.., |request| request.id == owner).flat_map(|request| request.orders.0).collect::<Vec<_>>();
        let next = self.calls.next + taken.len();
        drop(self.request.orders.0.splice(self.calls.next..self.calls.next, taken));
        self.calls.next = next;
    }

    // --- [CALLS]

    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<(ObjectReference, Observation<T>), Failure<R::Address, ProviderError>> {
        self.acquire(supplier, Intent::Create(&request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, id: &str, lost: Option<Uuid>) -> Result<(ObjectReference, Observation<T>), Failure<R::Address, ProviderError>> {
        self.acquire(supplier, Intent::Adopt { id, lost }).await
    }

    pub async fn release<T: Native>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference) -> Result<(), Failure<R::Address, ProviderError>> {
        self.give_up(supplier, object, Intent::Release(object)).await
    }

    pub async fn change<'input, T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        object: &'input ObjectReference,
        change: T::Change<'input>,
        forced: Option<T::Change<'input>>,
    ) -> Result<Observation<T>, Failure<R::Address, ProviderError>> {
        let (_, found) = boxed(|| self.perform(supplier, Intent::Change { object, change: &change, forced: forced.as_ref() })).await?;
        found.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    pub async fn remove<T: Native>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference) -> Result<(), Failure<R::Address, ProviderError>> {
        let is_adopted = object.owner.is_some_and(|owner| self.record.has_adopted(owner));
        self.give_up(supplier, object, if is_adopted { Intent::Release(object) } else { Intent::Remove(object) }).await
    }

    pub async fn abandoned<T: Native>(&mut self, supplier: &dyn Supplier<T>) -> Result<Vec<(Uuid, Observation<T>)>, Failure<R::Address, ProviderError>> {
        let left = self.record.abandoned_orders().filter_map(|record| Some((record.failure(), record.object().filter(|object| object.is_of::<T>())?)));
        let observations = left.map(async |(failure, object)| {
            let found = match supplier.recorded(object).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            };
            Ok::<_, Failure<R::Address, ProviderError>>(object.owner.zip(found).map(|(owner, found)| (owner, Observation { failure: found.failure.or_else(|| failure.map(str::to_owned)), ..found })))
        });
        let reading = stream::iter(observations).buffered(supplier.limits().concurrency.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>();
        let found = self.bounded(reading).await??;
        self.record.abandoned.retain(|request| request.object().is_some_and(|object| !object.is_of::<T>()) || found.iter().any(|(owner, _)| *owner == request.id));
        Ok(found)
    }

    async fn acquire<T: Native>(&mut self, supplier: &dyn Supplier<T>, intent: Intent<'_, '_, T>) -> Result<(ObjectReference, Observation<T>), Failure<R::Address, ProviderError>> {
        match boxed(|| self.perform(supplier, intent)).await? {
            (Answer::Object(object), Some(found)) => Ok((object, found)),
            (Answer::Settled | Answer::Object(_) | Answer::Failed { .. }, _) => Err(self.refused(Fault::Stale).into()),
        }
    }

    async fn give_up<T: Native>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference, intent: Intent<'_, '_, T>) -> Result<(), Failure<R::Address, ProviderError>> {
        boxed(|| self.perform(supplier, intent)).await?;
        self.record.abandoned.retain(|request| Some(request.id) != object.owner);
        Ok(())
    }

    async fn perform<T: Native>(&mut self, supplier: &dyn Supplier<T>, intent: Intent<'_, '_, T>) -> Result<(Answer, Option<Observation<T>>), Failure<R::Address, ProviderError>> {
        let (is_creation, is_change) = (matches!(intent, Intent::Create(_)), matches!(intent, Intent::Change { .. }));
        (self.request.outcome.is_none() || is_change).ok_or_else(|| self.refused(Fault::Stale))?;
        let ask = Ask::new(&intent).map_err(|source| self.refused(Fault::Incomparable(source.into())))?;
        let left = self.time_remaining()?;
        let (index, OrderRecord { ask, order, answer }) = self.begin(ask)?;
        let is_lost = is_creation && order.is_sent() && answer.is_none();
        let order = match self.calls.identified.take_if(|_| is_lost) {
            Some(object) => order.identified(object),
            None => order,
        };
        let reconciliation = Reconciliation::new(supplier, intent, order, left);
        let mut reconciliation = if answer.is_some() { reconciliation.answered() } else { reconciliation };
        let conclusion = boxed(|| reconciliation.run(self)).await;
        let order = reconciliation.into_order();
        let is_open = if self.request.outcome.is_none() { self.request.orders.0.get(index).is_some_and(|record| !record.is_answered()) } else { order.is_sent() };
        self.calls.underway.take_if(|_| !is_open);
        match conclusion? {
            Conclusion::Settled(found) => {
                let answer = match (answer, &found) {
                    (Some(answer), _) => answer,
                    (None, Some(found)) if ask.acquires() => Answer::Object(self.bounded(supplier.record(found, Some(order.owner))).await??),
                    (None, _) => Answer::Settled,
                };
                self.end(index, OrderRecord { ask, order, answer: Some(answer.clone()) });
                Ok((answer, found))
            }
            Conclusion::Failed { reason, object } => {
                let failed = object.map(|found| Answer::Failed { object: order.reference(supplier, &found), reason: reason.clone() });
                self.reject(index, OrderRecord { ask, order, answer: failed.or(answer).or(Some(Answer::Settled)) }, reason.clone()).await?;
                Err(self.refused(Fault::Rejected(reason)).into())
            }
            Conclusion::Unread(error) if is_creation || !self.request.orders.is_sent() || !matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced)) => Err(error.into()),
            Conclusion::Refused(error) | Conclusion::Unread(error) => {
                self.reject(index, OrderRecord { ask, order, answer: answer.or(Some(Answer::Settled)) }, Report::new(&error).to_string()).await?;
                Err(error.into())
            }
            Conclusion::Unresolved(error) => Err(self.refused(Fault::Unresolved(Report::new(&error).to_string())).into()),
            Conclusion::Awaiting(reason) => {
                if self.request.outcome.is_none() && self.request.waiting.as_ref().is_none_or(|waiting| waiting.reason != reason || !waiting.requires_action()) {
                    self.write(|request| request.wait(&reason, Awaited::Action)).await?;
                }
                Err(self.unfinished(Pending::Awaiting(reason)).into())
            }
        }
    }

    // --- [RECORDS]

    fn begin(&mut self, ask: Ask) -> Result<(usize, OrderRecord), ChangeError<R::Address>> {
        (!self.calls.is_underway()).ok_or_else(|| self.unfinished(Pending::Underway))?;
        let orders = if self.request.outcome.is_none() { self.request.orders.0.as_slice() } else { &[] };
        let is_same = |(index, record): &(usize, &OrderRecord)| record.ask == ask && (!record.is_answered() || ask.acquires() || index + 1 < orders.len());
        let recorded = orders.iter().enumerate().skip(self.calls.next).find(is_same).map(|(index, record)| (index, record.clone()));
        let is_first = self.request.receipt.is_none() && ask.acquires() && !orders.iter().any(|record| record.ask.acquires());
        let new = || OrderRecord { ask: ask.clone(), order: Order::new(if is_first { self.request.id } else { Uuid::new_v4() }), answer: None };
        let (index, record) = recorded.unwrap_or_else(|| (orders.len(), new()));
        self.calls.underway = Some((index, ask));
        Ok((index, record))
    }

    fn end(&mut self, index: usize, record: OrderRecord) {
        (self.calls.underway, self.request.waiting) = (None, None);
        if self.request.outcome.is_none() {
            self.calls.next = index + 1;
            self.request.orders.put(index, record);
        }
    }

    async fn reject(&mut self, index: usize, record: OrderRecord, reason: String) -> Result<(), ChangeError<R::Address>> {
        self.calls.underway = Some((index, record.ask.clone()));
        match (&self.request.outcome, &self.request.receipt) {
            (Some(_), _) => (),
            (None, Some(_)) => {
                self.record.abandoned.extend(self.request.left(record));
                self.calls.next = index;
                self.write(|request| drop(request.orders.0.try_remove(index))).await?;
            }
            (None, None) => {
                self.request.orders.put(index, record);
                self.request.end(Err(reason));
                self.record.retain(Request::clone(&self.request));
                self.save().await?;
            }
        }
        self.calls.underway = None;
        Ok(())
    }

    fn recorded(&self, order: &Order) -> Option<(usize, OrderRecord)> {
        let (index, ask) = self.calls.underway.clone().filter(|_| self.request.outcome.is_none())?;
        Some((index, OrderRecord { ask, order: order.clone(), answer: None }))
    }

    pub(crate) fn conclude_orders(&mut self) -> Result<(), ChangeError<R::Address>> {
        let is_forgotten = self.request.orders.0.iter().any(|record| record.ask.acquires() && !record.is_answered());
        (!self.calls.is_underway()).ok_or_else(|| self.unfinished(Pending::Underway))?;
        (!is_forgotten).ok_or_else(|| self.unfinished(Pending::Unobserved))?;
        self.request.orders.0.iter_mut().filter(|record| !record.is_answered()).for_each(|record| record.answer = Some(Answer::Settled));
        Ok(())
    }

    fn require_reviewed<T: Native>(&self, found: Option<&Observation<T>>) -> Result<(), ChangeError<R::Address>> {
        let reviewed = self.change.observed.as_ref().filter(|_| !self.request.has_ordered).zip(found);
        let compared = reviewed.map(|(reviewed, live)| Ok(matches_reviewed_fields(&R::native_fields(reviewed)?, &serde_json::to_value(&live.observed)?)));
        let is_reviewed = compared.transpose().map_err(|source: serde_json::Error| self.refused(Fault::Incomparable(source.into())))?;
        is_reviewed.is_none_or(identity).ok_or_else(|| self.refused(Fault::Stale))
    }
}

impl<R: Resources, E, T: Native> Journal<T> for Step<'_, R, E> {
    type Error = ChangeError<R::Address>;

    async fn read<O>(&self, work: impl Future<Output = O>) -> Result<O, Self::Error> { self.bounded(work).await }

    async fn sleep(&mut self, pause: Duration, reason: &str) -> Result<(), Self::Error> { self.pause(pause, reason).await }

    fn may_send(&self) -> Result<(), Self::Error> { self.time_to_order().map(drop) }

    async fn intend(&mut self, order: &Order, found: Option<&Observation<T>>) -> Result<(), Self::Error> {
        self.time_to_order()?;
        self.require_reviewed(found)?;
        if let Some((index, record)) = self.recorded(order) {
            let intend = |request: &mut Request<R>| {
                request.orders.put(index, record);
                request.has_ordered = true;
            };
            self.commit(intend).await?;
        }
        if self.change.recorded && self.request.outcome.is_none() { Ok(()) } else { self.admit().await.map(drop) }
    }

    async fn send<O>(&self, work: impl Future<Output = O>) -> Result<O, Self::Error> { self.before_deadline(work).await }

    async fn acknowledge(&mut self, order: &Order) -> Result<(), Self::Error> {
        let recorded = self.recorded(order);
        let former = recorded.as_ref().and_then(|(index, _)| self.request.orders.0.get(*index)?.order.submission().cloned());
        if let Some((index, record)) = recorded {
            self.write(|request| request.orders.put(index, record)).await?;
        }
        if let Some(submission) = order.submission().filter(|submission| former.as_ref() != Some(*submission)) {
            self.submitted(submission.id.as_deref());
        }
        Ok(())
    }
}

fn matches_reviewed_fields(reviewed: &Value, live: &Value) -> bool {
    match (reviewed, live) {
        (Value::Object(reviewed), Value::Object(live)) => reviewed.iter().all(|(name, reviewed)| live.get(name).is_some_and(|live| matches_reviewed_fields(reviewed, live))),
        _ => reviewed == live,
    }
}

impl Orders {
    fn put(&mut self, index: usize, record: OrderRecord) {
        match self.0.get_mut(index) {
            Some(former) => *former = record,
            None => self.0.push(record),
        }
    }
}

impl<R: Resources> Request<R> {
    fn left(&self, record: OrderRecord) -> Option<Self> {
        let id = record.object()?.owner?;
        let action = if record.ask.adopts() { Action::Adopt } else { Action::Create };
        let rejection = self.outcome.as_ref().and_then(|outcome| outcome.result.as_ref().err());
        let reason = record.failure().or(rejection.map(String::as_str)).unwrap_or("its request was undone").to_owned();
        let mut left = Self { id, action, receipt: None, secrets: None, orders: Orders(vec![record]), waiting: None, withdrawal: None, outcome: None, ..self.clone() };
        left.end(Err(reason));
        Some(left)
    }

    pub(crate) fn leave(&mut self) -> Vec<Self> { mem::take(&mut self.orders.0).into_iter().filter_map(|record| self.left(record)).collect() }

    pub fn owners(&self) -> impl Iterator<Item = Uuid> { iter::once(self.id).chain(self.orders.0.iter().map(|record| record.order.owner)) }

    #[must_use]
    pub fn object(&self) -> Option<&ObjectReference> { self.orders.0.iter().filter(|_| self.is_rejected()).find_map(OrderRecord::object) }

    pub fn claims_supplier<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool { self.orders.0.iter().any(|record| record.claims(provider, account, found)) }
}

impl<R: Resources> Record<R> {
    pub fn abandon(&mut self, request: Uuid, reason: String) -> Result<(), Fault> {
        let mut open = self.latest.take_if(|open| open.id == request && open.outcome.is_none() && !open.orders.is_answered()).ok_or(Fault::Stale)?;
        open.orders.0.retain(OrderRecord::is_answered);
        if open.receipt.is_some() {
            self.latest = Some(open);
        } else {
            open.end(Err(reason));
            self.retain(open);
        }
        Ok(())
    }

    fn abandoned_orders(&self) -> impl Iterator<Item = &OrderRecord> { self.abandoned.iter().flat_map(|request| &request.orders.0) }

    fn has_adopted(&self, owner: Uuid) -> bool { self.abandoned_orders().any(|record| record.order.owner == owner && record.ask.adopts()) }

    fn retain(&mut self, mut rejected: Request<R>) {
        let left = rejected.leave();
        self.latest = left.is_empty().then_some(rejected);
        self.abandoned.extend(left);
    }
}
