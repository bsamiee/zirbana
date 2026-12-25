use core::time::Duration;
use std::error::Report;

use futures::future::join_all;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{Identity, Looks, Lookup, Observation, Operation, Progress, ProviderError, Recorded, Refusal, Replay, Resource, Standing, Submission, Supplier};

use crate::execution::{Failure, Fault, Pending, Step};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub call: usize,
    pub sent: Timestamp,
    pub account: Option<String> = None,
    pub submission: Option<Submission> = None,
    pub object: Option<Recorded> = None,
    pub failure: Option<String> = None,
}

#[derive(Debug, Default)]
pub(crate) struct Calls {
    made: usize,
    taken: Option<(Taken, Identity)>,
}

#[derive(Debug, Clone, Copy)]
enum Taken {
    Adopted,
    Created,
}

pub trait Native = PartialEq + Resource + Serialize where for<'input> <Self as Resource>::Request<'input>: Clone;

enum Wanted<'input, T: Resource> {
    Created(T::Request<'input>),
    Adopted { identity: &'input Identity, lost: Option<Uuid> },
    Released(&'input Recorded),
    Changed { held: &'input Recorded, change: T::Change<'input>, forced: Option<T::Change<'input>> },
    Removed(&'input Recorded),
}

impl<T: Native> Wanted<'_, T> {
    async fn read(&self, supplier: &dyn Supplier<T>, request: Uuid, made: Option<&str>) -> Result<(Option<Observation<T>>, Standing), ProviderError> {
        Ok(match self {
            Self::Created(input) => {
                let found = match made {
                    Some(id) => match supplier.read(Lookup::Id(id)).await? {
                        Some(found) if found.owner.is_some() && !supplier.owns(&found, Some(request)) => return Err(supplier.provider().refuse(id, Refusal::Foreign)),
                        found => found,
                    },
                    None => supplier.made(input, request).await?,
                };
                let standing = found.as_ref().map_or(Standing::Differs, |found| if found.ready { Standing::Settled } else { Standing::Underway });
                (found, standing)
            }
            Self::Adopted { identity, .. } => {
                let found = supplier.read(Lookup::Id(&identity.id)).await?;
                let is_owned = found.as_ref().is_some_and(|found| found.is(supplier.provider(), identity) && supplier.owns(found, Some(request)));
                (found, if is_owned { Standing::Settled } else { Standing::Differs })
            }
            Self::Released(held) => {
                let found = supplier.read(Lookup::Id(&held.identity.id)).await?;
                let is_marked = found.as_ref().is_some_and(|found| supplier.is_marked(found, held));
                (found, if is_marked { Standing::Differs } else { Standing::Settled })
            }
            Self::Changed { held, change, .. } => {
                let found = supplier.require(held).await?;
                let standing = T::compare(&found, change, supplier.provider());
                (Some(found), standing)
            }
            Self::Removed(held) => {
                let found = supplier.recorded(held).await?;
                let standing = found.as_ref().map_or(Standing::Settled, T::removal);
                (found, standing)
            }
        })
    }

    async fn submit(&self, supplier: &dyn Supplier<T>, request: Uuid) -> Result<Submission, ProviderError> {
        match self {
            Self::Created(input) => supplier.create(input.clone(), request).await,
            Self::Adopted { identity, lost } => supplier.adopt(&Recorded { identity: (*identity).clone(), owner: Some(request), account: None }, *lost).await,
            Self::Released(held) => supplier.release(held).await,
            Self::Changed { held, change, .. } => supplier.change(held, change, request).await,
            Self::Removed(held) => supplier.remove(held, request).await,
        }
    }
}

enum Stage {
    Passed,
    Unsent,
    Unanswered,
    Following(Operation),
    Accepted,
    Shown,
    Failed(String),
}

enum Next {
    Done,
    Wait,
    Send,
    Fail(String),
    Unresolved,
}

struct Order<T> {
    receipt: Receipt,
    stage: Stage,
    heard: Option<Instant>,
    before: Option<Observation<T>>,
    seen: Option<Observation<T>>,
    looks: Looks,
}

impl<T: Native> Order<T> {
    fn resumed(recorded: Option<Receipt>, call: usize, now: Instant, wall: Timestamp) -> Self {
        let is_passed = recorded.as_ref().is_some_and(|receipt| receipt.call > call);
        let (stage, receipt) = match recorded.filter(|receipt| receipt.call == call) {
            Some(receipt) => (receipt.submission.as_ref().map_or(Stage::Unanswered, |submission| submission.operation.clone().map_or(Stage::Accepted, Stage::Following)), receipt),
            None => (if is_passed { Stage::Passed } else { Stage::Unsent }, Receipt { call, sent: wall, .. }),
        };
        let heard = now.checked_sub(Duration::try_from(wall.duration_since(receipt.sent)).unwrap_or_default());
        Self { receipt, stage, heard, before: None, seen: None, looks: Looks::default() }
    }

    fn is_recent(&self, now: Instant) -> bool { self.heard.is_some_and(|heard| now.duration_since(heard) < Duration::from_mins(5)) }

    fn is_unmoved(&self) -> bool {
        let is_same = |(before, seen): (&Observation<T>, &Observation<T>)| (&before.observed, &before.owner, before.ready, &before.failure) == (&seen.observed, &seen.owner, seen.ready, &seen.failure);
        self.before.as_ref().zip(self.seen.as_ref()).is_some_and(is_same)
    }

    fn look(&mut self, found: Option<Observation<T>>, is_creation: bool, now: Instant) {
        if is_creation && found.is_some() {
            self.heard = Some(now);
            if let Stage::Unsent | Stage::Unanswered | Stage::Accepted = self.stage {
                self.stage = Stage::Shown;
            }
        }
        self.seen = found;
    }

    fn next(&self, standing: Standing, replay: Option<Replay>, now: Instant, wall: Timestamp) -> Next {
        let age = || Duration::try_from(wall.duration_since(self.receipt.sent)).unwrap_or(Duration::MAX);
        match (&self.stage, replay, standing) {
            (Stage::Failed(reason), ..) if replay.is_some() || standing != Standing::Settled => Next::Fail(reason.clone()),
            (_, _, Standing::Settled) => Next::Done,
            (Stage::Passed, ..) if replay.is_none() || self.seen.is_some() => Next::Done,
            (Stage::Following(_), ..) | (_, None, Standing::Underway) | (Stage::Accepted, None, Standing::Refused(_)) => Next::Wait,
            (_, Some(_), _) if let Some(seen) = &self.seen => seen.failure.clone().map_or(Next::Wait, Next::Fail),
            (Stage::Accepted, None, Standing::Differs) if self.is_unmoved() => Next::Wait,
            (Stage::Unanswered, None, Standing::Refused(_)) if self.is_recent(now) => Next::Wait,
            (Stage::Unanswered, Some(replay), _) if replay.repeats(age()) => Next::Send,
            (Stage::Unsent, ..) | (_, None, _) => Next::Send,
            (_, Some(_), _) if self.is_recent(now) => Next::Wait,
            (Stage::Shown, ..) => Next::Fail("its supplier showed it and shows it no more".to_owned()),
            (_, Some(_), _) => Next::Unresolved,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> From<ProviderError> for Failure<Address, ProviderError> {
    fn from(error: ProviderError) -> Self { Self::Effect(error) }
}

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    #[must_use]
    pub fn reached(&self) -> usize { self.request.receipt::<Receipt>().ok().flatten().map_or(0, |receipt| receipt.call) }

    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Created(request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, identity: &Identity, lost: Option<Uuid>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Adopted { identity, lost }).await
    }

    pub async fn release<T: Native>(&mut self, supplier: &dyn Supplier<T>, held: &Recorded) -> Result<(), Failure<Address, ProviderError>> {
        self.converge(supplier, Wanted::Released(held)).await.map(drop)
    }

    pub async fn change<'input, T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        held: &'input Recorded,
        change: T::Change<'input>,
        forced: Option<T::Change<'input>>,
    ) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Changed { held, change, forced }).await
    }

    pub async fn remove<T: Native>(&mut self, supplier: &dyn Supplier<T>, held: &Recorded) -> Result<(), Failure<Address, ProviderError>> {
        self.converge(supplier, Wanted::Removed(held)).await.map(drop)
    }

    pub async fn abandoned<T: Native>(&mut self, supplier: &dyn Supplier<T>) -> Result<Vec<(Uuid, Observation<T>)>, Failure<Address, ProviderError>> {
        let looking = self.record.standing.iter().chain(&self.record.left).map(async |earlier| {
            let Some(Receipt { object: Some(object), failure, .. }) = earlier.rejected().map_err(|fault| self.refused(fault))? else { return Ok(None) };
            let found = match supplier.recorded(&object).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            };
            Ok(found.map(|found| (earlier.id, Observation { failure: found.failure.clone().or(failure), ..found })))
        });
        let found = join_all(looking).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, Failure<Address, ProviderError>>>()?;
        self.record.left.retain(|request| found.iter().any(|(id, _)| *id == request.id));
        Ok(found)
    }

    async fn found<T: Native>(&mut self, supplier: &dyn Supplier<T>, wanted: Wanted<'_, T>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.converge(supplier, wanted).await?.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    async fn converge<T: Native>(&mut self, supplier: &dyn Supplier<T>, mut wanted: Wanted<'_, T>) -> Result<Option<Observation<T>>, Failure<Address, ProviderError>> {
        let (begun, replay) = (Instant::now(), matches!(wanted, Wanted::Created(_)).then(|| supplier.replay()));
        let halfway = self.deadline.map(|end| begun + end.saturating_duration_since(begun) / 2);
        let mut order = Order::resumed(self.receipt()?, self.calls.made, begun, Timestamp::now());
        self.calls.made += 1;
        loop {
            let now = Instant::now();
            let is_late = halfway.is_some_and(|halfway| halfway <= now) && matches!(wanted, Wanted::Changed { forced: Some(_), .. });
            if let Stage::Following(operation) = &order.stage {
                let progress = supplier.status(operation).await?;
                order.heard = Some(now);
                match progress {
                    Progress::Pending { after } if !is_late => {
                        self.pause(order.looks.after(after)).await?;
                        continue;
                    }
                    Progress::Pending { .. } => (),
                    Progress::Awaiting(step) => return Err(self.unfinished(Pending::Awaiting(step)).into()),
                    Progress::Failed { reason } => order.stage = Stage::Failed(reason),
                    Progress::Finished => order.stage = Stage::Accepted,
                    Progress::Ending { .. } => order.stage = Stage::Passed,
                    Progress::Expired => order.stage = Stage::Unanswered,
                }
            }
            let made = order.receipt.submission.as_ref().and_then(|submission| submission.id.as_deref());
            let standing = match wanted.read(supplier, self.request.id, made).await {
                Ok((found, standing)) => {
                    order.look(found, replay.is_some(), now);
                    standing
                }
                Err(error) => {
                    let is_gone = matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced));
                    if is_gone && !order.is_recent(now) {
                        self.reject(supplier, Report::new(&error).to_string(), None).await?;
                    }
                    return Err(Failure::Effect(error));
                }
            };
            match order.next(standing, replay, now, Timestamp::now()) {
                Next::Done => {
                    match (&wanted, &order.seen) {
                        (Wanted::Created(_), Some(found)) => self.calls.taken = Some((Taken::Created, found.identity.clone())),
                        (Wanted::Adopted { .. }, Some(found)) if supplier.marks() => self.calls.taken = Some((Taken::Adopted, found.identity.clone())),
                        (Wanted::Removed(held), _) => self.record.left.retain(|request| Some(request.id) != held.owner),
                        _ => (),
                    }
                    return Ok(order.seen);
                }
                Next::Wait =>
                    if !(is_late && self.insist(supplier, &mut wanted, &mut order).await?) {
                        self.pause(order.looks.after(None)).await?;
                    },
                Next::Send => {
                    let is_first = matches!(order.stage, Stage::Unsent);
                    if matches!(order.stage, Stage::Unanswered) {
                        self.pause(order.looks.after(None)).await?;
                    }
                    match self.send(supplier, &wanted, &mut order).await {
                        Err(Failure::Effect(error)) if error.is_rejected() => {
                            let is_declined = error.refusal().is_some() || error.status().is_some_and(|status| matches!(status.as_u16(), 400 | 405 | 409 | 422 | 501));
                            if !(is_declined && self.insist(supplier, &mut wanted, &mut order).await?) {
                                if is_first || replay.is_none() {
                                    self.reject(supplier, Report::new(&error).to_string(), None).await?;
                                }
                                return Err(Failure::Effect(error));
                            }
                        }
                        sent => sent?,
                    }
                }
                Next::Fail(reason) =>
                    if !self.insist(supplier, &mut wanted, &mut order).await? {
                        self.reject(supplier, reason.clone(), replay.and(order.seen).map(|seen| seen.identity)).await?;
                        return Err(self.refused(Fault::Rejected(reason)).into());
                    },
                Next::Unresolved => return Err(self.refused(Fault::Unresolved("its supplier shows no object of it".to_owned())).into()),
            }
        }
    }

    async fn send<T: Native>(&mut self, supplier: &dyn Supplier<T>, wanted: &Wanted<'_, T>, order: &mut Order<T>) -> Result<(), Failure<Address, ProviderError>> {
        self.remaining()?;
        match order.stage {
            Stage::Unsent => {
                if let (0, Some(reviewed), Some(seen)) = (order.receipt.call, &self.change.observed, &order.seen) {
                    let live = serde_json::to_value(&seen.observed).map_err(|source| self.refused(Fault::unusable("observation", source)))?;
                    is_within(reviewed, &live).ok_or_else(|| self.refused(Fault::Stale))?;
                }
                order.receipt.sent = Timestamp::now();
                if matches!(wanted, Wanted::Created(_)) {
                    order.receipt.account = supplier.account().await?;
                }
            }
            Stage::Unanswered => supplier.verify_account(&format!("the order {}", self.request.id), order.receipt.account.as_deref()).await?,
            _ => (),
        }
        self.submit(&order.receipt).await?;
        let submission = wanted.submit(supplier, self.request.id).await?;
        self.submitted(submission.id.as_deref());
        if !matches!(order.stage, Stage::Unanswered) {
            order.looks = Looks::default();
        }
        order.stage = submission.operation.clone().map_or(Stage::Accepted, Stage::Following);
        order.receipt.submission = Some(submission);
        (order.heard, order.before) = (Some(Instant::now()), order.seen.take());
        Ok(self.submit(&order.receipt).await?)
    }

    async fn insist<T: Native>(&mut self, supplier: &dyn Supplier<T>, wanted: &mut Wanted<'_, T>, order: &mut Order<T>) -> Result<bool, Failure<Address, ProviderError>> {
        let Wanted::Changed { held, forced, .. } = wanted else { return Ok(false) };
        let Some(change) = forced.take() else { return Ok(false) };
        let stronger = Wanted::Changed { held, change, forced: None };
        match self.send(supplier, &stronger, order).await {
            Err(Failure::Effect(error)) if error.refusal().is_some() => Ok(false),
            sent => sent.map(|()| {
                *wanted = stronger;
                true
            }),
        }
    }

    async fn reject<T: Native>(&mut self, supplier: &dyn Supplier<T>, reason: String, left: Option<Identity>) -> Result<(), Failure<Address, ProviderError>> {
        let failure = left.as_ref().map(|_| reason.clone());
        let Some((taken, identity)) = self.calls.taken.clone().or_else(|| left.map(|identity| (Taken::Created, identity))) else {
            return Ok(self.settle(Err(reason)).await?);
        };
        let object = supplier.record(identity, Some(self.request.id)).await?;
        if let Some(receipt) = self.receipt::<Receipt>()? {
            self.request.submit(&Receipt { object: Some(object), failure, ..receipt }).map_err(|fault| self.refused(fault))?;
        }
        self.request.settle(Err(reason));
        let request = self.request.clone();
        self.record.latest = None;
        if matches!(taken, Taken::Created) && self.record.standing.as_ref().is_some_and(|earlier| earlier.id != request.id) {
            self.record.left.retain(|earlier| earlier.id != request.id);
            self.record.left.push(request);
        } else {
            self.record.standing = Some(request);
        }
        Ok(self.save().await?)
    }
}

fn is_within(reviewed: &Value, live: &Value) -> bool {
    match (reviewed, live) {
        (Value::Object(reviewed), Value::Object(live)) => reviewed.iter().all(|(name, reviewed)| live.get(name).is_some_and(|live| is_within(reviewed, live))),
        _ => reviewed == live,
    }
}

impl<Address> Request<Address> {
    fn rejected(&self) -> Result<Option<Receipt>, Fault> { if matches!(self.outcome, Some(Err(_))) { self.receipt() } else { Ok(None) } }

    pub fn object(&self) -> Result<Option<Recorded>, Fault> { Ok(self.rejected()?.and_then(|receipt| receipt.object)) }
}

impl<Address> Record<Address> {
    pub fn decide(&mut self, request: Uuid, object: Option<&str>) -> Result<(), Fault> {
        let open = self.latest.as_mut().filter(|held| held.id == request && held.outcome.is_none()).ok_or(Fault::Stale)?;
        let next = match (object, open.receipt::<Receipt>()) {
            (Some(object), sent) => Some(Receipt { submission: Some(Submission::new(object, None)), ..sent?.unwrap_or(Receipt { call: 0, sent: open.at, .. }) }),
            (None, Ok(Some(receipt))) => receipt.call.checked_sub(1).map(|call| Receipt { call, sent: open.at, submission: None, ..receipt }),
            (None, Ok(None) | Err(_)) => None,
        };
        match next {
            Some(receipt) => open.submit(&receipt),
            None => {
                open.settle(Err("an operator found that it created nothing".to_owned()));
                Ok(())
            }
        }
    }
}
