use core::{future::ready, time::Duration};
use std::{borrow::Cow, error};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::comparison::{Difference, SyncStatus};
use crate::errors::{ProviderError, Refusal};
use crate::operations::{Operation, Progress};
use crate::orders::{Act, Idempotency, Intent, Submission};
use crate::polling::{Deadline, PollingBackoff};
use crate::provider::Provider;
use crate::resource::{Condition, Identity, Lookup, NativeScope, ObjectReference, Observation, Ownership, Resource};
use crate::supplier::Supplier;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    pub id: Uuid,
    pub kind: Cow<'static, str>,
    pub act: Act,
    digest: Option<Uuid>,
    stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Stage {
    Unsent,
    Unanswered(Dispatch),
    Refused { dispatch: Dispatch, reason: String },
    Accepted { dispatch: Dispatch, submission: Submission, awaiting: Option<Awaiting> },
    Ended,
    Acquired { sent: Option<Timestamp>, object: ObjectReference },
    Failed { object: ObjectReference, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Dispatch {
    pub at: Timestamp,
    pub sought: Option<Timestamp> = None,
    account: Option<String> = None,
    scope: Option<NativeScope> = None,
    target: Option<Identity> = None,
    differences: Vec<Difference> = Vec::new(),
    is_forced: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Awaiting {
    pub since: Timestamp,
    pub step: String,
}

impl Order {
    pub fn failed(id: Uuid, object: ObjectReference, reason: String) -> Self { Self { id, kind: object.kind.clone(), act: Act::Create, digest: None, stage: Stage::Failed { object, reason } } }

    pub const fn stage(&self) -> &Stage { &self.stage }

    pub const fn is_open(&self) -> bool { self.dispatch().is_some() }

    pub fn has_same_ask(&self, other: &Self) -> bool { (&self.kind, self.act, self.digest) == (&other.kind, other.act, other.digest) }

    pub const fn object(&self) -> Option<&ObjectReference> { if let Stage::Acquired { object, .. } | Stage::Failed { object, .. } = &self.stage { Some(object) } else { None } }

    pub const fn awaiting(&self) -> Option<&Awaiting> { if let Stage::Accepted { awaiting: Some(awaiting), .. } = &self.stage { Some(awaiting) } else { None } }

    pub fn sent(&self) -> Option<Timestamp> { if let Stage::Acquired { sent, .. } = &self.stage { *sent } else { self.dispatch().map(|dispatch| dispatch.at) } }

    pub fn native_id(&self) -> Option<&str> {
        match &self.stage {
            Stage::Accepted { submission, .. } => submission.id.as_deref(),
            Stage::Acquired { object, .. } | Stage::Failed { object, .. } => Some(&object.identity.id),
            Stage::Unsent | Stage::Unanswered(_) | Stage::Refused { .. } | Stage::Ended => None,
        }
    }

    pub fn claims<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool {
        let (ordered, scope) = self.place();
        (self.is_open() || self.object().is_some())
            && found.is_owned_by(self.id)
            && ordered == account
            && scope.is_none_or(|scope| scope.contains(provider, &found.location))
            && self.identity().is_none_or(|identity| found.identity == *identity)
            && self.native_id().is_none_or(|id| found.identity.id.eq_ignore_ascii_case(id))
    }

    const fn dispatch(&self) -> Option<&Dispatch> {
        match &self.stage {
            Stage::Unanswered(dispatch) | Stage::Refused { dispatch, .. } | Stage::Accepted { dispatch, .. } => Some(dispatch),
            Stage::Unsent | Stage::Ended | Stage::Acquired { .. } | Stage::Failed { .. } => None,
        }
    }

    fn place(&self) -> (Option<&str>, Option<&NativeScope>) {
        let dispatched = self.dispatch().map(|dispatch| (dispatch.account.as_deref(), dispatch.scope.as_ref()));
        dispatched.or_else(|| self.object().map(|object| (object.account.as_deref(), object.scope.as_ref()))).unwrap_or_default()
    }

    fn identity(&self) -> Option<&Identity> { self.dispatch().and_then(|dispatch| dispatch.target.as_ref()).or_else(|| self.object().map(|object| &object.identity)) }

    fn target<T: Resource>(&self) -> Option<ObjectReference> {
        let (account, scope) = self.place();
        Some(ObjectReference { account: account.map(str::to_owned), scope: scope.cloned(), ..ObjectReference::new::<T>(self.identity()?.clone(), None) })
    }

    fn operation(&self) -> Option<&Operation> { if let Stage::Accepted { submission, .. } = &self.stage { Some(&submission.operation).filter(|operation| !operation.is_finished()) } else { None } }

    fn repeats(&self, idempotency: Idempotency, wall: Timestamp) -> bool { self.sent().is_some_and(|sent| idempotency.repeats(Duration::try_from(wall.duration_since(sent)).unwrap_or(Duration::MAX))) }
}

impl<T: Resource> Intent<'_, '_, T> {
    pub fn order(&self, id: Uuid) -> Result<Order, serde_json::Error> {
        let asked = match self {
            Self::Create(_) => None,
            Self::Adopt { id, .. } => Some((*id, None, None)),
            Self::Release(object) | Self::Remove(object) => Some((object.identity.id.as_str(), Some(&object.identity.immutable), None)),
            Self::Change { object, change, .. } => Some((object.identity.id.as_str(), Some(&object.identity.immutable), Some(*change))),
        };
        let digest = asked.map(|asked| serde_json::to_vec(&asked).map(|json| Uuid::new_v5(&Uuid::NAMESPACE_OID, &json))).transpose()?;
        Ok(Order { id, kind: Cow::Borrowed(T::KIND), act: self.into(), digest, stage: Stage::Unsent })
    }
}

// --- [JOURNALS]

pub trait Journal<T: Resource> {
    type Error;

    fn read<O>(&self, work: impl Future<Output = O>) -> impl Future<Output = Result<O, Self::Error>>;

    fn sleep(&mut self, pause: Duration, reason: &str) -> impl Future<Output = Result<(), Self::Error>>;

    fn may_send(&self) -> Result<(), Self::Error> { Ok(()) }

    fn intend(&mut self, _: &Order, _: Option<&Observation<T>>) -> impl Future<Output = Result<(), Self::Error>> { ready(Ok(())) }

    fn send<O>(&self, work: impl Future<Output = O>) -> impl Future<Output = Result<O, Self::Error>>;

    fn acknowledge(&mut self, _: &Order) -> impl Future<Output = Result<(), Self::Error>> { ready(Ok(())) }
}

impl<T: Resource> Journal<T> for Deadline {
    type Error = ProviderError;

    async fn read<O>(&self, work: impl Future<Output = O>) -> Result<O, ProviderError> { self.run(work).await.ok_or(ProviderError::TimedOut) }

    async fn sleep(&mut self, pause: Duration, _: &str) -> Result<(), ProviderError> {
        (pause < self.left()).ok_or(ProviderError::TimedOut)?;
        sleep(pause).await;
        Ok(())
    }

    async fn send<O>(&self, work: impl Future<Output = O>) -> Result<O, ProviderError> { self.run(work).await.ok_or(ProviderError::TimedOut) }
}

// --- [RECONCILIATION]

#[derive(Debug)]
pub enum Conclusion<T> {
    Settled(Option<Observation<T>>),
    Refused(ProviderError),
    Failed(String),
    Awaiting(String),
    Unresolved(ProviderError),
    Unread(ProviderError),
}

enum Verdict {
    Open,
    Overdue,
    Due,
    Awaiting(String),
    Failed(String),
    Refused { refusal: ProviderError, is_first: bool },
}

enum Turn {
    Gentle,
    Forced(Option<ProviderError>),
}

enum Command<T> {
    Ask { after: Option<Duration>, verdict: Verdict },
    Submit(Turn),
    End(Conclusion<T>),
}

impl<T> From<Verdict> for Command<T> {
    fn from(verdict: Verdict) -> Self { Self::Ask { after: None, verdict } }
}

#[derive(Debug)]
pub struct Reconciliation<'call, 'input, T: Resource> {
    supplier: &'call dyn Supplier<T>,
    intent: Intent<'call, 'input, T>,
    order: Order,
    pub identified: Option<&'call str>,
    pub given_up: Option<&'call str>,
    found: Option<Observation<T>>,
    reason: Option<ProviderError>,
    begun: Instant,
    limit: Duration,
    contact: Option<Instant>,
    is_earlier: bool,
    force_after: Option<Duration>,
    backoff: PollingBackoff,
}

impl<'call, 'input, T: Resource> Reconciliation<'call, 'input, T> {
    pub fn new(supplier: &'call dyn Supplier<T>, intent: Intent<'call, 'input, T>, order: Order, limit: Duration) -> Self {
        let (begun, is_earlier) = (Instant::now(), order.is_open());
        let elapsed = order.sent().map(|sent| Duration::try_from(Timestamp::now().duration_since(sent)).unwrap_or_default());
        let has_force = matches!(intent, Intent::Change { forced: Some(_), .. }) && !order.dispatch().is_some_and(|dispatch| dispatch.is_forced);
        Self {
            supplier,
            intent,
            order,
            identified: None,
            given_up: None,
            found: None,
            reason: None,
            begun,
            limit,
            contact: elapsed.and_then(|elapsed| begun.checked_sub(elapsed)),
            is_earlier,
            force_after: has_force.then(|| limit / 2),
            backoff: PollingBackoff::from(supplier.limits().pauses),
        }
    }

    pub const fn order(&self) -> &Order { &self.order }

    pub fn shows_by(&self) -> Option<Timestamp> {
        let dispatch = self.order.dispatch().filter(|dispatch| dispatch.sought.is_none() && self.order.operation().is_none())?;
        dispatch.at.checked_add(self.supplier.limits().propagation).ok().filter(|shown| *shown > Timestamp::now())
    }

    // --- [EXECUTION]

    pub async fn run<J: Journal<T>>(&mut self, journal: &mut J) -> Result<Conclusion<T>, J::Error> {
        let (supplier, subject, (account, scope)) = (self.supplier, format!("the order {}", self.order.id), self.order.place());
        let verified = journal.read(supplier.verify_scope(&subject, account, scope)).await?;
        let mut command = verified.map_or_else(|error| Command::End(Conclusion::Unread(self.report(error))), |()| Verdict::Open.into());
        loop {
            let saved = self.order.clone();
            command = match command {
                Command::Ask { after, verdict } => {
                    if matches!(verdict, Verdict::Due) {
                        journal.may_send()?;
                    }
                    if let Some(pause) = after {
                        journal.sleep(pause, &self.awaited()).await?;
                    }
                    match (&verdict, self.order.operation()) {
                        (Verdict::Open, Some(operation)) => {
                            let progress = journal.read(supplier.status(operation)).await?;
                            self.progressed(progress, Instant::now(), Timestamp::now())
                        }
                        _ => {
                            let found = journal.read(self.observe()).await?;
                            self.looked(found, verdict, Instant::now(), Timestamp::now())
                        }
                    }
                }
                Command::Submit(turn) => {
                    let former = self.order.stage.clone();
                    match self.submit(journal, &turn).await? {
                        Some(reply) => self.replied(reply, turn, former, Instant::now()),
                        None => Verdict::Open.into(),
                    }
                }
                Command::End(conclusion) => return self.conclude(conclusion, journal).await,
            };
            if self.order != saved {
                journal.acknowledge(&self.order).await?;
            }
        }
    }

    async fn observe(&self) -> Result<Option<Observation<T>>, ProviderError> {
        let (supplier, order) = (self.supplier, &self.order);
        match self.intent {
            Intent::Create(request) => {
                let found = match order.native_id().or(self.identified) {
                    None => supplier.recover(request, order.id).await?,
                    Some(id) => supplier.read(Lookup::Id(id)).await?.filter(|found| found.owner.is_some() || supplier.guarantees().ownership != Ownership::Writable),
                };
                let (provider, (account, scope)) = (supplier.provider(), order.place());
                match found {
                    Some(found) if !supplier.owns(&found, Some(order.id)) => Err(provider.refuse(&found.identity.id, Refusal::Foreign)),
                    Some(found)
                        if scope.is_some_and(|scope| !scope.contains(provider, &found.location))
                            || account.zip(found.observed.native_account()).is_some_and(|(expected, supplied)| expected != supplied) =>
                        Err(provider.refuse(&found.identity.id, Refusal::Replaced)),
                    found => Ok(found),
                }
            }
            Intent::Adopt { id, .. } => match order.target::<T>() {
                Some(target) => supplier.require(&target).await.map(Some),
                None => supplier.read(Lookup::Id(id)).await?.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent)).map(Some),
            },
            Intent::Release(object) => supplier.marked(object).await,
            Intent::Change { object, .. } => supplier.require(object).await.map(Some),
            Intent::Remove(object) => match supplier.recorded(object).await {
                Err(error) if order.stage != Stage::Unsent && error.refusal() == Some(Refusal::Replaced) => Ok(None),
                found => found,
            },
        }
    }

    async fn submit<J: Journal<T>>(&mut self, journal: &mut J, turn: &Turn) -> Result<Option<Result<Submission, ProviderError>>, J::Error> {
        let supplier = self.supplier;
        if let Stage::Refused { reason, .. } = &self.order.stage
            && journal.may_send().is_err()
        {
            return Ok(Some(Err(ProviderError::sdk(supplier.provider(), "take the order")(reason.clone()))));
        }
        let account = match (self.order.dispatch(), self.found.as_ref().and_then(|found| found.observed.native_account())) {
            (Some(dispatch), _) => dispatch.account.clone(),
            (None, Some(account)) => Some(account.to_owned()),
            (None, None) => match journal.read(supplier.account()).await? {
                Ok(account) => account,
                Err(error) => return Ok(Some(Err(error))),
            },
        };
        let (intent, is_repeated) = (self.intent_of(turn), matches!(self.order.stage, Stage::Unanswered(_) | Stage::Accepted { .. }));
        self.dispatch(account, turn, Timestamp::now());
        journal.intend(&self.order, self.found.as_ref()).await?;
        if is_repeated && self.order.act == Act::Create && !self.order.repeats(supplier.guarantees().idempotency, Timestamp::now()) {
            return Ok(None);
        }
        journal.send(intent.send(supplier, self.found.as_ref(), self.order.id)).await.map(Some)
    }

    fn dispatch(&mut self, account: Option<String>, turn: &Turn, wall: Timestamp) {
        let (intent, is_forced) = (self.intent_of(turn), self.is_forced(turn));
        let differences = intent.compare(self.supplier, self.found.as_ref(), self.order.id).differences;
        let dispatch = match &self.order.stage {
            Stage::Unanswered(former) if (former.is_forced, &former.differences) == (is_forced, &differences) => Dispatch { sought: None, ..former.clone() },
            _ => {
                let scope = Some(self.supplier.native_scope(self.found.as_ref().map(|found| &found.location)));
                Dispatch { at: wall, account, scope, target: self.found.as_ref().map(|found| found.identity.clone()), differences, is_forced, .. }
            }
        };
        self.order.stage = Stage::Unanswered(dispatch);
    }

    async fn conclude<J: Journal<T>>(&mut self, conclusion: Conclusion<T>, journal: &mut J) -> Result<Conclusion<T>, J::Error> {
        let acquired = match (&conclusion, self.order.act) {
            (Conclusion::Settled(found), Act::Create | Act::Adopt) if self.order.object().is_none() => found.as_ref(),
            (Conclusion::Failed(_), Act::Create) => self.found.as_ref(),
            _ => None,
        };
        let object = match acquired {
            Some(found) => match journal.read(self.supplier.record(found, Some(self.order.id))).await? {
                Ok(object) => Some(object),
                Err(error) => return Ok(Conclusion::Unread(self.report(error))),
            },
            None => None,
        };
        self.order.stage = match (&conclusion, object) {
            (Conclusion::Awaiting(_) | Conclusion::Unresolved(_) | Conclusion::Unread(_), _) => return Ok(conclusion),
            (Conclusion::Failed(reason), Some(object)) => Stage::Failed { object, reason: reason.clone() },
            (Conclusion::Settled(_) | Conclusion::Refused(_), Some(object)) => Stage::Acquired { sent: self.order.sent(), object },
            (Conclusion::Settled(_), None) if self.order.object().is_some() => return Ok(conclusion),
            (Conclusion::Settled(_) | Conclusion::Refused(_) | Conclusion::Failed(_), None) => Stage::Ended,
        };
        journal.acknowledge(&self.order).await?;
        Ok(conclusion)
    }

    // --- [TRANSITIONS]

    fn looked(&mut self, found: Result<Option<Observation<T>>, ProviderError>, verdict: Verdict, now: Instant, wall: Timestamp) -> Command<T> {
        match (self.order.act, found) {
            (_, Err(error)) => self.unread(error, verdict, now),
            (Act::Create, Ok(Some(found))) => self.appeared(found, verdict, now),
            (Act::Create, Ok(None)) => self.absent(verdict, now, wall),
            (Act::Adopt | Act::Release | Act::Change | Act::Remove, Ok(found)) => self.changed(found, verdict, now),
        }
    }

    fn progressed(&mut self, progress: Result<Progress, ProviderError>, now: Instant, wall: Timestamp) -> Command<T> {
        let progress = match progress {
            Ok(progress) => progress,
            Err(error) => return self.unread(error, Verdict::Open, now),
        };
        (self.contact, self.reason) = (Some(now), None);
        let is_overdue = self.force_in(now) == Some(Duration::ZERO);
        let Stage::Accepted { dispatch, submission, awaiting } = &mut self.order.stage else { return Verdict::Open.into() };
        let told = awaiting.take();
        match progress {
            Progress::Pending { .. } if is_overdue => Verdict::Overdue.into(),
            Progress::Pending { after } => self.wait(after, now),
            Progress::Failed { reason } => Verdict::Failed(reason).into(),
            Progress::Awaiting(step) => {
                let told = told.filter(|told| told.step == step);
                let is_told = told.is_some();
                *awaiting = Some(told.unwrap_or_else(|| Awaiting { since: wall, step: step.clone() }));
                if is_told && self.given_up.is_some() { Verdict::Awaiting(step).into() } else { Command::End(Conclusion::Awaiting(step)) }
            }
            Progress::Expired if submission.id.is_none() => {
                self.order.stage = Stage::Unanswered(dispatch.clone());
                Verdict::Open.into()
            }
            Progress::Finished | Progress::Expired => {
                submission.operation = Operation::default();
                Verdict::Open.into()
            }
            Progress::Ending => {
                self.order.stage = Stage::Ended;
                Verdict::Open.into()
            }
        }
    }

    fn unread(&mut self, error: ProviderError, verdict: Verdict, now: Instant) -> Command<T> {
        let (after, cause) = (error.retry_after(), error.refusal());
        match (verdict, &self.order.stage) {
            _ if cause == Some(Refusal::Unproven) => Command::End(Conclusion::Unread(self.report(error))),
            (Verdict::Refused { refusal, is_first: true }, _) if cause == Some(Refusal::Foreign) => Command::End(Conclusion::Refused(refusal)),
            (_, Stage::Refused { .. }) if cause == Some(Refusal::Foreign) => Command::Submit(Turn::Gentle),
            (verdict, _) if after.is_some() || cause == Some(Refusal::Absent) && self.is_recent(now) => {
                self.reason = Some(error);
                Command::Ask { after: Some(self.backoff.after(after)), verdict }
            }
            (Verdict::Refused { refusal, is_first }, stage) => {
                if let (true, Stage::Unanswered(dispatch)) = (is_first, stage) {
                    self.order.stage = Stage::Refused { dispatch: dispatch.clone(), reason: error::Report::new(&refusal).to_string() };
                }
                Command::End(Conclusion::Unread(refusal.unconfirmed()))
            }
            _ if matches!(cause, Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign)) => self.unseen(Conclusion::Unread(self.report(error))),
            _ => Command::End(Conclusion::Unread(self.report(error))),
        }
    }

    // --- [REPLIES]

    fn replied(&mut self, reply: Result<Submission, ProviderError>, turn: Turn, former: Stage, now: Instant) -> Command<T> {
        match (reply, &self.order.stage, turn) {
            (Err(unsent), Stage::Unsent, _) => Command::End(Conclusion::Unread(unsent)),
            (Err(refusal), Stage::Refused { .. }, _) => Command::End(Conclusion::Refused(refusal)),
            (Ok(submission), Stage::Unanswered(dispatch), _) => {
                if !matches!(former, Stage::Unanswered(_)) {
                    self.backoff = PollingBackoff::from(self.supplier.limits().pauses);
                }
                self.order.stage = Stage::Accepted { dispatch: dispatch.clone(), submission, awaiting: None };
                (self.is_earlier, self.contact, self.reason) = (false, Some(now), None);
                Verdict::Open.into()
            }
            (Ok(_), ..) => Verdict::Open.into(),
            (Err(lost), ..) if !lost.is_rejected() => {
                (self.is_earlier, self.contact, self.reason) = (false, Some(now), Some(lost));
                Verdict::Open.into()
            }
            (Err(refusal), ..) if self.order.act == Act::Create => Verdict::Refused { refusal, is_first: matches!(former, Stage::Unsent | Stage::Refused { .. }) }.into(),
            (Err(refusal), _, turn) => {
                self.order.stage = former;
                match turn {
                    Turn::Gentle => self.declined(refusal),
                    Turn::Forced(Some(first)) => Command::End(Conclusion::Refused(self.report(first))),
                    Turn::Forced(None) => Verdict::Open.into(),
                }
            }
        }
    }

    fn declined(&mut self, error: ProviderError) -> Command<T> {
        let is_declined = error.refusal().is_some() || error.status().is_some_and(|status| matches!(status.as_u16(), 400 | 405 | 409 | 422 | 501));
        match self.force_after.take_if(|_| is_declined) {
            Some(_) => Command::Submit(Turn::Forced(Some(error))),
            None => Command::End(Conclusion::Refused(self.report(error))),
        }
    }

    // --- [CREATIONS]

    fn appeared(&mut self, found: Observation<T>, verdict: Verdict, now: Instant) -> Command<T> {
        (self.contact, self.reason) = (Some(now), None);
        let failure = match (verdict, &found.condition) {
            (Verdict::Awaiting(step), _) => return Command::End(Conclusion::Awaiting(step)),
            (Verdict::Failed(reason), _) => Some(reason),
            (_, Condition::Failed(reason)) => Some(reason.clone()),
            (_, Condition::Ready | Condition::Pending | Condition::Leaving) => None,
        };
        if let (Some(dispatch), None) = (self.order.dispatch().cloned(), self.order.native_id()) {
            self.order.stage = Stage::Accepted { dispatch, submission: Submission::new(&found.identity.id, ()), awaiting: None };
        }
        match failure {
            Some(reason) => self.failed(reason, Some(found)),
            None if found.is_ready() => Command::End(Conclusion::Settled(Some(found))),
            None => {
                self.found = Some(found);
                self.wait(None, now)
            }
        }
    }

    fn absent(&mut self, verdict: Verdict, now: Instant, wall: Timestamp) -> Command<T> {
        let (is_repeatable, is_recent) = (self.order.repeats(self.supplier.guarantees().idempotency, wall), self.is_recent(now));
        match (verdict, &self.order.stage) {
            (Verdict::Failed(reason), _) => self.failed(reason, None),
            (Verdict::Awaiting(step), _) => self.unseen(Conclusion::Awaiting(step)),
            (Verdict::Refused { refusal, is_first: true }, _) => Command::End(Conclusion::Refused(refusal)),
            (Verdict::Refused { refusal, is_first: false }, _) => Command::End(Conclusion::Unread(refusal.unconfirmed())),
            (_, Stage::Unsent)
                if let Intent::Create(request) = self.intent
                    && let Err(refusal) = self.supplier.check(request) =>
                Command::End(Conclusion::Refused(refusal)),
            (_, Stage::Unsent | Stage::Refused { .. }) => Command::Submit(Turn::Gentle),
            (Verdict::Due, Stage::Unanswered(_)) if is_repeatable => Command::Submit(Turn::Gentle),
            (_, Stage::Unanswered(_)) if is_repeatable && (self.given_up.is_none() || !is_recent) => self.repeat(),
            _ if is_recent => self.wait(None, now),
            (_, Stage::Unanswered(_) | Stage::Accepted { .. }) if self.found.is_none() => {
                if let Stage::Unanswered(dispatch) | Stage::Accepted { dispatch, .. } = &mut self.order.stage {
                    dispatch.sought = Some(wall);
                }
                let overdue = self.overdue();
                self.unseen(Conclusion::Unresolved(overdue))
            }
            _ => self.failed("the supplier no longer reports the object".to_owned(), None),
        }
    }

    // --- [CHANGES]

    fn changed(&mut self, found: Option<Observation<T>>, verdict: Verdict, now: Instant) -> Command<T> {
        let comparison = self.intent_of(&Turn::Gentle).compare(self.supplier, found.as_ref(), self.order.id);
        let is_next = self.order.dispatch().is_none_or(|dispatch| dispatch.differences != comparison.differences);
        let (is_working, is_recent) = (self.order.operation().is_some(), self.is_recent(now));
        self.found = found;
        match (&self.order.stage, verdict, comparison.status()) {
            (_, _, SyncStatus::Synced) | (Stage::Ended | Stage::Acquired { .. } | Stage::Failed { .. }, ..) => Command::End(Conclusion::Settled(self.found.take())),
            (_, Verdict::Awaiting(step), _) => self.unseen(Conclusion::Awaiting(step)),
            (_, Verdict::Failed(reason), _) => match self.force_after.take() {
                Some(_) => Command::Submit(Turn::Forced(None)),
                None => self.failed(reason, None),
            },
            _ if is_working => self.wait(None, now),
            (_, _, SyncStatus::Progressing) | (Stage::Accepted { .. }, _, SyncStatus::Refused(Refusal::State(_))) => self.wait(None, now),
            (Stage::Unanswered(_), _, SyncStatus::Refused(Refusal::State(_))) if is_recent => self.wait(None, now),
            (_, _, SyncStatus::Refused(refusal)) => self.declined(self.refuse(refusal)),
            (Stage::Unsent | Stage::Refused { .. }, _, SyncStatus::OutOfSync) | (Stage::Unanswered(_), Verdict::Due, SyncStatus::OutOfSync) => Command::Submit(Turn::Gentle),
            (_, _, SyncStatus::OutOfSync) if is_next => Command::Submit(Turn::Gentle),
            (Stage::Unanswered(_), _, SyncStatus::OutOfSync) => self.repeat(),
            (Stage::Accepted { .. }, _, SyncStatus::OutOfSync) if self.is_earlier && !is_recent => Command::Submit(Turn::Gentle),
            (Stage::Accepted { .. }, _, SyncStatus::OutOfSync) => self.wait(None, now),
        }
    }

    // --- [TIME]

    fn repeat(&mut self) -> Command<T> {
        match self.given_up {
            Some(reason) => self.failed(reason.to_owned(), None),
            None => Command::Ask { after: Some(self.backoff.after(self.reason.as_ref().and_then(ProviderError::retry_after))), verdict: Verdict::Due },
        }
    }

    fn wait(&mut self, asked: Option<Duration>, now: Instant) -> Command<T> {
        match self.force_in(now) {
            Some(Duration::ZERO) => {
                self.force_after = None;
                Command::Submit(Turn::Forced(None))
            }
            due => {
                let pause = self.backoff.within(asked, self.limit.saturating_sub(now.duration_since(self.begun)));
                Command::Ask { after: Some(pause.min(due.unwrap_or(Duration::MAX))), verdict: Verdict::Open }
            }
        }
    }

    fn force_in(&self, now: Instant) -> Option<Duration> { self.force_after.map(|after| after.saturating_sub(now.duration_since(self.begun))) }

    fn is_recent(&self, now: Instant) -> bool {
        let is_sought = self.order.dispatch().is_some_and(|dispatch| dispatch.sought.is_some());
        !is_sought && self.contact.is_some_and(|contact| now.duration_since(contact) < self.supplier.limits().propagation)
    }

    // --- [TURNS]

    fn is_forced(&self, turn: &Turn) -> bool { matches!(turn, Turn::Forced(_)) || self.order.dispatch().is_some_and(|dispatch| dispatch.is_forced) }

    fn intent_of(&self, turn: &Turn) -> Intent<'call, 'input, T> { if self.is_forced(turn) { self.intent.forced() } else { self.intent } }

    // --- [FAILURES]

    fn failed(&mut self, reason: String, object: Option<Observation<T>>) -> Command<T> {
        self.found = object;
        Command::End(Conclusion::Failed(reason))
    }

    fn unseen(&mut self, conclusion: Conclusion<T>) -> Command<T> {
        match self.given_up.filter(|_| self.order.is_open()) {
            Some(reason) => self.failed(reason.to_owned(), None),
            None => Command::End(conclusion),
        }
    }

    fn refuse(&self, refusal: Refusal) -> ProviderError {
        let provider = self.supplier.provider();
        match &self.found {
            Some(found) => provider.refuse(&found.identity.id, refusal),
            None => provider.refuse(format_args!("the {} of {}", T::KIND, self.order.id), refusal),
        }
    }

    const fn pending(&self) -> &'static str {
        match (self.order.act, &self.found) {
            (_, None) => "the supplier does not show it",
            (Act::Create, Some(_)) => "it is not ready yet",
            (Act::Adopt | Act::Release | Act::Change | Act::Remove, Some(_)) => "the supplier has not confirmed the change",
        }
    }

    fn awaited(&self) -> String {
        let changing = self.order.dispatch().filter(|_| self.order.act == Act::Change).into_iter().flat_map(|dispatch| &dispatch.differences);
        match (&self.reason, self.order.operation()) {
            (Some(error), _) => error::Report::new(error).to_string(),
            (None, Some(_)) => "the supplier still works on it".to_owned(),
            (None, None) => format!("{}{}", self.pending(), changing.format_with(" and", |difference, out| out(&format_args!(" of {}", difference.field)))),
        }
    }

    fn overdue(&mut self) -> ProviderError {
        let error = self.reason.take().unwrap_or_else(|| self.refuse(Refusal::State(self.pending())));
        self.report(error)
    }

    fn report(&self, error: ProviderError) -> ProviderError { if self.order.stage == Stage::Unsent { error } else { error.unconfirmed() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> dyn Supplier<T> + '_ {
    pub(crate) async fn reconcile(&self, intent: Intent<'_, '_, T>, id: Uuid, earlier: Option<Duration>, action: &'static str, mut deadline: Deadline) -> Result<Observation<T>, ProviderError> {
        let order = intent.order(id).map_err(ProviderError::sdk(self.provider(), action))?;
        let dispatch = earlier.map(|elapsed| Dispatch { at: Timestamp::now().checked_sub(elapsed).unwrap_or(Timestamp::MIN), .. });
        let mut reconciliation = Reconciliation::new(self, intent, Order { stage: dispatch.map_or(Stage::Unsent, Stage::Unanswered), ..order }, deadline.left());
        let failed = |reason: String| ProviderError::sdk(self.provider(), action)(reason).unconfirmed();
        match reconciliation.run(&mut deadline).await {
            Ok(Conclusion::Settled(Some(found))) => Ok(found),
            Ok(Conclusion::Settled(None)) => Err(reconciliation.refuse(Refusal::Absent)),
            Ok(Conclusion::Refused(error) | Conclusion::Unresolved(error) | Conclusion::Unread(error)) => Err(error),
            Ok(Conclusion::Failed(reason) | Conclusion::Awaiting(reason)) => {
                let object = reconciliation.order.object().map(|object| format!("{} {}: ", T::KIND, object.identity.id));
                Err(failed(format!("{}{reason}", object.unwrap_or_default())))
            }
            Err(_) => Err(reconciliation.overdue()),
        }
    }
}
