use core::{convert::identity, pin::Pin, time::Duration};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::reconciliation::{Awaiting, Conclusion, Journal, Order, Reconciliation, Stage};
use zirbana_accounts::{Act, Condition, Intent, Lookup, ObjectReference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::errors::{AbandonedObject, ChangeError, Failure, Fault, Pending};
use crate::execution::{Finding, Step, boxed};
use crate::graph::Action;
use crate::record::{Awaited, Outcome, Request, Waiting};
use crate::resources::Resources;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin<'input> {
    Create,
    Adopt { id: &'input str, owner: Option<Uuid> },
    Existing(&'input str),
}

#[derive(Debug, Default)]
pub(crate) struct Calls {
    next: usize,
    begun: Option<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> From<ProviderError> for Failure<Address, ProviderError> {
    fn from(error: ProviderError) -> Self { Self::Effect(error) }
}

impl<R: Resources, E> Step<'_, R, E> {
    // --- [OBJECTS]

    pub async fn obtain<T: Resource>(
        &mut self,
        supplier: &dyn Supplier<T>,
        origin: Origin<'_>,
        current: Option<ObjectReference>,
        create: impl AsyncFnOnce(&mut Self) -> Result<(ObjectReference, Observation<T>), E>,
    ) -> Result<(ObjectReference, Observation<T>), E>
    where
        E: From<Failure<R::Address, ProviderError>>,
    {
        match boxed(|| self.take(supplier, origin, current)).await? {
            Some(taken) => Ok(taken),
            None => create(self).await,
        }
    }

    async fn take<T: Resource>(
        &mut self,
        supplier: &dyn Supplier<T>,
        origin: Origin<'_>,
        current: Option<ObjectReference>,
    ) -> Result<Option<(ObjectReference, Observation<T>)>, Failure<R::Address, ProviderError>> {
        let provider = supplier.provider();
        let managed = self.current().and_then(R::object).filter(|object| object.owner.is_some()).cloned();
        let requiring = current.map(async |current| {
            let found = self.bounded(supplier.require(&current)).await??;
            Ok::<_, Failure<R::Address, ProviderError>>((ObjectReference { identity: found.identity.clone(), ..current }, found))
        });
        let held = OptionFuture::from(requiring).await.transpose()?;
        if let Some((_, found)) = held.as_ref().filter(|(object, _)| object.owner.is_some()) {
            self.record.abandoned.retain(|request| !request.object().is_some_and(|object| object.is_of::<T>() && found.identity == object.identity));
        }
        let mut left = self.abandoned(supplier).await?;
        left.retain(|(_, found)| T::removal(found) != SyncStatus::Synced);
        let is_vacant = held.is_none() && managed.is_none();
        let takes = |(object, found): &(ObjectReference, Observation<T>)| match origin {
            Origin::Create => is_vacant && !self.has_adopted(object) && found.failure().is_none(),
            Origin::Existing(id) => is_vacant && found.identity.has_id(id),
            Origin::Adopt { id, .. } => found.identity.has_id(id),
        };
        let former = match left.as_slice() {
            [] => None,
            [only] if takes(only) => left.pop(),
            _ => {
                let objects =
                    left.into_iter().map(|(object, found)| AbandonedObject { request: object.owner.unwrap_or_default(), id: object.identity.id, failure: found.failure().map(str::to_owned) });
                return Err(self.refused(Fault::Abandoned(objects.collect())).into());
            }
        };
        match (held, origin) {
            (Some(held), _) => Ok(Some(held)),
            (None, Origin::Create) => {
                let taken = self.record.abandoned.extract_if(.., |request| former.as_ref().is_some_and(|(object, _)| Some(request.id) == object.owner)).flat_map(|request| request.orders);
                let (next, orders) = (self.calls.next, taken.collect_vec());
                self.calls.next += orders.len();
                drop(self.request.orders.splice(next..next, orders));
                Ok(former)
            }
            (None, Origin::Adopt { id, owner }) => {
                let former = former.and_then(|(object, _)| object.owner);
                let adopted = self.adopt(supplier, id, owner.or(former)).await?;
                self.record.abandoned.retain(|request| Some(request.id) != former);
                Ok(Some(adopted))
            }
            (None, Origin::Existing(id)) => {
                (!self.has_created::<T>()).ok_or_else(|| self.refused(Fault::Unresolved(format!("the request ordered an object, and its declaration now names {id}"))))?;
                if let Some(object) = managed.or_else(|| former.map(|(object, _)| object)) {
                    self.release(supplier, &object).await?;
                }
                let found = self.bounded(supplier.read(Lookup::Id(id))).await??.ok_or_else(|| provider.refuse(id, Refusal::Absent))?;
                Ok(Some((self.bounded(supplier.record(&found, None)).await??, found)))
            }
        }
    }

    pub async fn abandoned<T: Resource>(&mut self, supplier: &dyn Supplier<T>) -> Result<Vec<(ObjectReference, Observation<T>)>, Failure<R::Address, ProviderError>> {
        let left = self.record.abandoned.iter().flat_map(|request| &request.orders).filter_map(|order| Some((order.stage(), order.object().filter(|object| object.is_of::<T>())?)));
        let observations = left.map(async |(stage, object)| {
            let found = match supplier.recorded(object).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            };
            Ok::<_, Failure<R::Address, ProviderError>>(found.map(|found| match stage {
                Stage::Failed { reason, .. } if matches!(found.condition, Condition::Ready | Condition::Pending) =>
                    (object.clone(), Observation { condition: Condition::Failed(reason.clone()), ..found }),
                _ => (object.clone(), found),
            }))
        });
        let reading = stream::iter(observations).buffered(supplier.limits().concurrency.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>();
        let found = self.bounded(reading).await??;
        self.record.abandoned.retain(|request| request.object().is_some_and(|object| !object.is_of::<T>()) || found.iter().any(|(object, _)| object.owner == Some(request.id)));
        Ok(found)
    }

    pub fn has_created<T: Resource>(&self) -> bool { self.request.orders.iter().any(|order| order.act == Act::Create && order.kind == T::KIND && order.sent().is_some()) }

    fn has_adopted(&self, object: &ObjectReference) -> bool { self.record.abandoned.iter().any(|request| request.action == Action::Adopt && Some(request.id) == object.owner) }

    // --- [CALLS]

    pub async fn create<T: Resource>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<(ObjectReference, Observation<T>), Failure<R::Address, ProviderError>> {
        let (object, found) = self.settle(supplier, Intent::Create(&request)).await?;
        object.zip(found).ok_or_else(|| self.refused(Fault::Stale).into())
    }

    pub async fn adopt<T: Resource>(&mut self, supplier: &dyn Supplier<T>, id: &str, lost: Option<Uuid>) -> Result<(ObjectReference, Observation<T>), Failure<R::Address, ProviderError>> {
        let (object, found) = self.settle(supplier, Intent::Adopt { id, lost }).await?;
        object.zip(found).ok_or_else(|| self.refused(Fault::Stale).into())
    }

    pub async fn change<'input, T: Resource>(
        &mut self,
        supplier: &dyn Supplier<T>,
        object: &'input ObjectReference,
        change: T::Change<'input>,
        forced: Option<T::Change<'input>>,
    ) -> Result<Observation<T>, Failure<R::Address, ProviderError>> {
        let (_, found) = self.settle(supplier, Intent::Change { object, change: &change, forced: forced.as_ref() }).await?;
        found.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    pub async fn release<T: Resource>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference) -> Result<(), Failure<R::Address, ProviderError>> {
        self.settle(supplier, Intent::Release(object)).await.map(drop)
    }

    pub async fn remove<T: Resource>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference) -> Result<(), Failure<R::Address, ProviderError>> {
        let intent = if self.has_adopted(object) { Intent::Release(object) } else { Intent::Remove(object) };
        self.settle(supplier, intent).await.map(drop)
    }

    fn settle<'call, T: Resource>(
        &'call mut self,
        supplier: &'call dyn Supplier<T>,
        intent: Intent<'call, '_, T>,
    ) -> Pin<Box<impl Future<Output = Result<(Option<ObjectReference>, Option<Observation<T>>), Failure<R::Address, ProviderError>>>>> {
        Box::pin(async move {
            let limit = self.time_to_answer()?;
            let (index, order) = self.begin(intent)?;
            let waiting = order.awaiting().map(Waiting::from);
            let (identified, given_up) = match self.finding() {
                Some(Finding::Object(object)) if order.is_open() => (Some(self.require_fit(index, object)?), None),
                Some(Finding::Nothing(reason)) => (None, Some(reason.as_str())),
                Some(Finding::Object(_) | Finding::Unknown) | None => (None, None),
            };
            let mut reconciliation = Reconciliation::new(supplier, intent, order, limit);
            (reconciliation.identified, reconciliation.given_up) = (identified, given_up);
            let conclusion = boxed(|| reconciliation.run(self)).await;
            let order = reconciliation.order().clone();
            let conclusion = conclusion.map_err(|mut error| {
                if let Fault::Unfinished(Pending::Underway { until }) = &mut error.fault {
                    *until = reconciliation.shows_by();
                }
                error
            });
            let is_gone = |error: &ProviderError| order.act != Act::Create && self.request.has_ordered && matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced));
            let (rejection, failure) = match conclusion? {
                Conclusion::Settled(found) => {
                    let object = order.object().cloned();
                    self.request.note(index, order);
                    self.calls.next = index + 1;
                    if let Intent::Release(object) | Intent::Remove(object) = intent {
                        self.record.abandoned.retain(|request| Some(request.id) != object.owner);
                    }
                    return Ok((object, found));
                }
                Conclusion::Failed(reason) => (Some(reason.clone()), self.refused(Fault::Rejected { reason, waiting: waiting.filter(|_| given_up.is_some()) }).into()),
                Conclusion::Refused(error) => (Some(Report::new(&error).to_string()), error.into()),
                Conclusion::Unread(error) => (is_gone(&error).then(|| Report::new(&error).to_string()), error.into()),
                Conclusion::Unresolved(error) => (None, self.refused(Fault::Unresolved(Report::new(&error).to_string())).into()),
                Conclusion::Awaiting(reason) => (None, self.unfinished(Pending::Awaiting(reason)).into()),
            };
            if let Some(reason) = rejection {
                self.reject(index, order, reason).await?;
            }
            Err(failure)
        })
    }

    // --- [ORDERS]

    fn begin<T: Resource>(&mut self, intent: Intent<'_, '_, T>) -> Result<(usize, Order), ChangeError<R::Address>> {
        let (request, acquires) = (&self.request, matches!(intent, Intent::Create(_) | Intent::Adopt { .. }));
        (request.outcome.is_none() || matches!(intent, Intent::Change { .. })).ok_or_else(|| self.refused(Fault::Stale))?;
        self.require_ended()?;
        let is_first = acquires && request.receipt.is_none() && request.orders.iter().all(|order| order.id != request.id);
        let order = intent.order(if is_first { request.id } else { Uuid::new_v4() }).map_err(|source| self.refused(Fault::Incomparable(source.into())))?;
        let is_repeated = |(index, known): &(usize, &Order)| known.has_same_ask(&order) && (known.is_open() || acquires || index + 1 < request.orders.len());
        let known = request.orders.iter().enumerate().skip(self.calls.next).find(is_repeated).map(|(index, known)| (index, known.clone()));
        let (index, order) = known.unwrap_or((request.orders.len(), order));
        self.calls.begun = Some(index);
        Ok((index, order))
    }

    fn require_ended(&self) -> Result<(), ChangeError<R::Address>> {
        let is_open = self.calls.begun.and_then(|index| self.request.orders.get(index)).is_some_and(Order::is_open);
        (!is_open).ok_or_else(|| self.unfinished(Pending::Underway { until: None }))
    }

    fn require_fit<'object>(&self, index: usize, object: &'object str) -> Result<&'object str, ChangeError<R::Address>> {
        let open = self.request.orders.iter().enumerate().filter(|(_, order)| order.is_open());
        let nameless = open.filter(|(_, order)| order.act == Act::Create && order.native_id().is_none()).collect_vec();
        match nameless.as_slice() {
            [(only, _)] if *only == index => Ok(object),
            [] => Err(self.refused(Fault::Invalid(format!("{object} fits none of its orders, as each creation has its object already")))),
            several => {
                let orders = several.iter().format_with(" and ", |(_, order), out| out(&format_args!("{} {}", order.kind, order.id)));
                Err(self.refused(Fault::Invalid(format!("{object} can be the object of {orders}"))))
            }
        }
    }

    async fn reject(&mut self, index: usize, order: Order, reason: String) -> Result<(), ChangeError<R::Address>> {
        self.calls.next = index;
        self.write(|request, record| match (&request.outcome, &request.receipt) {
            (Some(_), _) => request.note(index, order),
            (None, Some(_)) => {
                drop(request.orders.drain(index..request.orders.len().min(index + 1)));
                record.abandoned.extend(request.left(order));
            }
            (None, None) => {
                request.note(index, order);
                request.end(Err(reason));
            }
        })
        .await
    }

    pub(crate) fn begin_orders(&mut self) { self.calls = Calls::default(); }

    pub(crate) fn conclude_orders(&mut self) -> Result<(), ChangeError<R::Address>> {
        self.require_ended()?;
        let is_forgotten = |order: &Order| order.is_open() && matches!(order.act, Act::Create | Act::Adopt);
        (!self.request.orders.iter().any(is_forgotten)).ok_or_else(|| self.unfinished(Pending::Unobserved))?;
        self.request.orders.retain(|order| !order.is_open());
        Ok(())
    }

    fn require_reviewed<T: Resource>(&self, found: Option<&Observation<T>>) -> Result<(), ChangeError<R::Address>> {
        let reviewed = self.change.observed.as_ref().filter(|_| !self.request.has_ordered).zip(found);
        let compared = reviewed.map(|(reviewed, live)| Ok(matches_reviewed_fields(&R::native_fields(reviewed)?, &serde_json::to_value(&live.observed)?)));
        let is_reviewed = compared.transpose().map_err(|source: serde_json::Error| self.refused(Fault::Incomparable(source.into())))?;
        is_reviewed.is_none_or(identity).ok_or_else(|| self.refused(Fault::Stale))
    }
}

impl<R: Resources, E, T: Resource> Journal<T> for Step<'_, R, E> {
    type Error = ChangeError<R::Address>;

    async fn read<O>(&self, work: impl Future<Output = O>) -> Result<O, Self::Error> { self.bounded(work).await }

    async fn sleep(&mut self, pause: Duration, reason: &str) -> Result<(), Self::Error> { self.pause(pause, reason).await }

    fn may_send(&self) -> Result<(), Self::Error> { self.time_to_order().map(drop) }

    async fn intend(&mut self, order: &Order, found: Option<&Observation<T>>) -> Result<(), Self::Error> {
        self.time_to_order()?;
        self.require_reviewed(found)?;
        let index = self.calls.begun.unwrap_or(self.request.orders.len());
        self.commit(|request| {
            request.note(index, order.clone());
            request.has_ordered = true;
        })
        .await?;
        if self.change.recorded && self.request.outcome.is_none() { Ok(()) } else { self.admit().await.map(drop) }
    }

    async fn send<O>(&self, work: impl Future<Output = O>) -> Result<O, Self::Error> { self.before_deadline(work).await }

    async fn acknowledge(&mut self, order: &Order) -> Result<(), Self::Error> {
        let index = self.calls.begun.unwrap_or(self.request.orders.len());
        let former = self.request.orders.get(index).cloned();
        if !order.is_open() || former.as_ref() == Some(order) {
            return Ok(());
        }
        self.write(|request, _| request.note(index, order.clone())).await?;
        let submitted = |order: &Order| matches!(order.stage(), Stage::Accepted { .. }).then(|| order.native_id().map(str::to_owned));
        if let Some(object) = submitted(order).filter(|object| former.as_ref().and_then(submitted).as_ref() != Some(object)) {
            self.submitted(object.as_deref());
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

// --- [RECORDS]

impl From<&Awaiting> for Waiting {
    fn from(Awaiting { since, step }: &Awaiting) -> Self { Self { since: *since, reason: step.clone(), awaited: Awaited::Action } }
}

impl<R: Resources> Request<R> {
    pub fn object(&self) -> Option<&ObjectReference> { self.orders.iter().filter(|_| self.is_rejected()).find_map(Order::object) }

    pub fn claims_supplier<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool { self.orders.iter().any(|order| order.claims(provider, account, found)) }

    fn note(&mut self, index: usize, order: Order) { drop(self.orders.splice(index..self.orders.len().min(index + 1), [order])); }

    pub(crate) fn left(&self, order: Order) -> Option<Self> {
        order.object()?;
        let failure = if let Stage::Failed { reason, .. } = order.stage() { Some(reason) } else { None };
        let rejection = self.outcome.as_ref().and_then(|outcome| outcome.result.as_ref().err());
        let reason = failure.or(rejection).cloned().unwrap_or_else(|| "its request was undone".to_owned());
        let action = if order.act == Act::Adopt { Action::Adopt } else { Action::Create };
        let outcome = Some(Outcome { at: Timestamp::now(), result: Err(reason) });
        Some(Self { id: order.id, action, receipt: None, secrets: None, orders: vec![order], waiting: None, withdrawal: None, outcome, ..self.clone() })
    }
}
