use core::{future::ready, ops::Not, time::Duration};
use std::error;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::comparison::{Comparison, Difference, SyncStatus};
use crate::errors::{ProviderError, Refusal, present};
use crate::operations::{Operation, Progress};
use crate::orders::{Guarantees, Idempotency, Recovery, Submission, unproven};
use crate::polling::{Deadline, PollingBackoff};
use crate::provider::{Provider, is_same};
use crate::resource::{Identity, Lookup, NativeScope, ObjectReference, Observation, Owner, Ownership, Resource, UNOWNED};
use crate::supplier::Supplier;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    pub owner: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatch: Option<Dispatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dispatch {
    at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<NativeScope> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<Identity> = None,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    differences: Vec<Difference> = Vec::new(),
    #[serde(default, skip_serializing_if = "Not::not")]
    is_forced: bool = false,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refusal: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submission: Option<Submission> = None,
    #[serde(skip)]
    identified: Option<String> = None,
}

impl Dispatch {
    fn elapsed(&self, wall: Timestamp) -> Option<Duration> { wall.duration_since(self.at).try_into().ok() }
}

impl Order {
    #[must_use]
    pub const fn new(owner: Uuid) -> Self { Self { owner, dispatch: None } }

    pub(crate) fn sent(owner: Uuid, elapsed: Duration) -> Self {
        let at = Timestamp::now().checked_sub(elapsed).unwrap_or(Timestamp::MIN);
        Self { owner, dispatch: Some(Dispatch { at, .. }) }
    }

    #[must_use]
    pub fn identified(self, id: String) -> Self {
        let dispatch = self.dispatch.map(|dispatch| Dispatch { identified: Some(id), ..dispatch });
        Self { dispatch, ..self }
    }

    #[must_use]
    pub const fn is_sent(&self) -> bool { self.dispatch.is_some() }

    #[must_use]
    pub fn submission(&self) -> Option<&Submission> { self.dispatch.as_ref()?.submission.as_ref() }

    #[must_use]
    pub fn claims<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> bool {
        self.dispatch.as_ref().is_some_and(|Dispatch { account: ordered, scope, target, submission, .. }| {
            found.is_owned_by(self.owner)
                && ordered.as_deref() == account
                && scope.as_ref().is_some_and(|scope| scope.contains(provider, &found.location))
                && target.as_ref().is_none_or(|target| found.is(provider, target))
                && submission.as_ref().and_then(|submission| submission.id.as_deref()).is_none_or(|id| is_same(provider, &found.identity.id, id))
        })
    }

    #[must_use]
    pub fn reference<T: Resource>(&self, supplier: &dyn Supplier<T>, found: &Observation<T>) -> ObjectReference {
        let account = found.observed.native_account().map(str::to_owned).or_else(|| self.dispatch.as_ref()?.account.clone());
        ObjectReference { account, scope: Some(supplier.native_scope(Some(&found.location))), ..ObjectReference::new::<T>(found.identity.clone(), Some(self.owner)) }
    }

    fn object(&self) -> Option<&str> {
        let Dispatch { submission, identified, .. } = self.dispatch.as_ref()?;
        submission.as_ref().and_then(|submission| submission.id.as_deref()).or(identified.as_deref())
    }

    fn target<T: Resource>(&self) -> Option<ObjectReference> {
        let Dispatch { account, scope, target, .. } = self.dispatch.as_ref()?;
        Some(ObjectReference { account: account.clone(), scope: scope.clone(), ..ObjectReference::new::<T>(target.clone()?, None) })
    }

    fn is_forced(&self) -> bool { self.dispatch.as_ref().is_some_and(|dispatch| dispatch.is_forced) }

    fn repeats(&self, idempotency: Idempotency, wall: Timestamp) -> bool { self.dispatch.as_ref().is_some_and(|dispatch| idempotency.repeats(dispatch.elapsed(wall).unwrap_or(Duration::MAX))) }
}

// --- [INTENTS]

#[derive(Debug)]
pub enum Intent<'call, 'input, T: Resource> {
    Create(&'call T::Request<'input>),
    Adopt { id: &'call str, lost: Option<Uuid> },
    Release(&'call ObjectReference),
    Change { object: &'call ObjectReference, change: &'call T::Change<'input>, forced: Option<&'call T::Change<'input>> },
    Remove(&'call ObjectReference),
}

enum Report<T> {
    Order(Recovery<T>),
    Object { found: Option<Observation<T>>, comparison: Comparison },
}

impl<T: Resource> Intent<'_, '_, T> {
    async fn observe(&self, supplier: &dyn Supplier<T>, order: &Order) -> Result<Report<T>, ProviderError> {
        let found = match self {
            Self::Create(request) => return supplier.ordered(request, order).await.map(Report::Order),
            Self::Adopt { id, .. } => match order.target::<T>() {
                Some(target) => Some(supplier.require(&target).await?),
                None => Some(supplier.read(Lookup::Id(id)).await?.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent))?),
            },
            Self::Release(object) => supplier.marked(object).await?,
            Self::Change { object, .. } => Some(supplier.require(object).await?),
            Self::Remove(object) => match supplier.recorded(object).await {
                Err(error) if order.is_sent() && error.refusal() == Some(Refusal::Replaced) => None,
                found => found?,
            },
        };
        let comparison = self.compare(supplier, order.owner, order.is_forced(), found.as_ref());
        Ok(Report::Object { found, comparison })
    }

    fn compare(&self, supplier: &dyn Supplier<T>, owner: Uuid, is_forced: bool, found: Option<&Observation<T>>) -> Comparison {
        let owned = |object: &ObjectReference, comparison: Comparison| {
            let refusal = (object.owner.is_none() && comparison.status() == SyncStatus::OutOfSync).then_some(UNOWNED);
            Comparison { refusal: comparison.refusal.or(refusal), ..comparison }
        };
        match (self, found) {
            (Self::Create(_), _) | (_, None) => Comparison::default(),
            (Self::Adopt { lost, .. }, Some(found)) => Comparison::of(supplier.adoption(found, owner, *lost), Difference::new("owner", Some(owner), &found.owner)),
            (Self::Release(_), Some(found)) => Comparison::of(SyncStatus::OutOfSync, Difference::new("owner", None::<Uuid>, &found.owner)),
            (Self::Change { object, change, forced }, Some(found)) => owned(object, supplier.compare(found, forced.filter(|_| is_forced).unwrap_or(*change))),
            (Self::Remove(object), Some(found)) => owned(object, Comparison::of(T::removal(found), Difference::new("object", Value::Null, T::remainder(found)))),
        }
    }

    async fn submit(&self, supplier: &dyn Supplier<T>, order: &Order, found: Option<&Observation<T>>) -> Result<Submission, ProviderError> {
        let absent = |id: &str| supplier.provider().refuse(id, Refusal::Absent);
        let (found, operation) = match (self, found) {
            (Self::Create(request), _) => return supplier.create((*request).clone(), order.owner).await,
            (Self::Adopt { .. }, Some(found)) => (found, supplier.mark(found, order.owner).await?),
            (Self::Release(_), Some(found)) => (found, supplier.mark(found, Owner::NOBODY).await?),
            (Self::Change { change, forced, .. }, Some(found)) => (found, supplier.apply(found, forced.filter(|_| order.is_forced()).unwrap_or(*change), order.owner).await?),
            (Self::Remove(_), Some(found)) => (found, present(supplier.delete(found, order.owner).await)?.flatten()),
            (Self::Adopt { id, .. }, None) => return Err(absent(id)),
            (Self::Release(object) | Self::Change { object, .. } | Self::Remove(object), None) => return Err(absent(&object.identity.id)),
        };
        Ok(Submission::new(&found.identity.id, operation))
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
    Failed { reason: String, object: Option<Observation<T>> },
    Awaiting(String),
    Unresolved(ProviderError),
    Unread(ProviderError),
}

#[derive(Debug)]
enum Stage {
    Unsent,
    Refused(String),
    Unanswered,
    Repeating,
    Running(Operation),
    Accepted,
    Observed,
    Ending,
    Failed(String),
}

impl From<&Order> for Stage {
    fn from(order: &Order) -> Self {
        match &order.dispatch {
            Some(Dispatch { submission: Some(Submission { operation, .. }), .. }) => operation.clone().map_or(Self::Accepted, Self::Running),
            Some(Dispatch { refusal: Some(reason), .. }) => Self::Refused(reason.clone()),
            Some(Dispatch { refusal: None, .. }) => Self::Unanswered,
            None => Self::Unsent,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Never,
    Earlier,
    Here,
}

enum Evidence<T> {
    Elapsed,
    Progress(Result<Progress, ProviderError>),
    Report(Result<Report<T>, ProviderError>),
    Confirmed { refusal: ProviderError, report: Result<Report<T>, ProviderError> },
    Reply(Result<Submission, ProviderError>),
    Forced { refusal: Option<ProviderError>, former: Box<Order>, reply: Result<Submission, ProviderError> },
}

enum Command<T> {
    Poll(Operation),
    Observe,
    Confirm { refusal: ProviderError, after: Option<Duration> },
    Pause(Duration),
    Repeat(Duration),
    Submit,
    Renew { refusal: ProviderError },
    Force { refusal: Option<ProviderError> },
    End(Conclusion<T>),
}

#[derive(Debug)]
pub struct Reconciliation<'call, 'input, T: Resource> {
    supplier: &'call dyn Supplier<T>,
    intent: Intent<'call, 'input, T>,
    order: Order,
    stage: Stage,
    sent: Sent,
    found: Option<Observation<T>>,
    reason: Option<ProviderError>,
    begun: Instant,
    limit: Duration,
    contact: Option<Instant>,
    force_after: Option<Duration>,
    backoff: PollingBackoff,
}

impl<'call, 'input, T: Resource> Reconciliation<'call, 'input, T> {
    #[must_use]
    pub fn new(supplier: &'call dyn Supplier<T>, intent: Intent<'call, 'input, T>, order: Order, limit: Duration) -> Self {
        let (begun, stage) = (Instant::now(), Stage::from(&order));
        let sent = if matches!(stage, Stage::Unsent) { Sent::Never } else { Sent::Earlier };
        let elapsed = order.dispatch.as_ref().map(|dispatch| dispatch.elapsed(Timestamp::now()).unwrap_or_default());
        let has_force = matches!(intent, Intent::Change { forced: Some(_), .. }) && !order.is_forced();
        Self {
            supplier,
            intent,
            order,
            stage,
            sent,
            found: None,
            reason: None,
            begun,
            limit,
            contact: elapsed.and_then(|elapsed| begun.checked_sub(elapsed)),
            force_after: has_force.then(|| limit / 2),
            backoff: PollingBackoff::from(supplier.limits().pauses),
        }
    }

    #[must_use]
    pub fn answered(self) -> Self { Self { stage: Stage::Ending, ..self } }

    #[must_use]
    pub fn into_order(self) -> Order { self.order }

    // --- [EXECUTION]

    pub async fn run<J: Journal<T>>(&mut self, journal: &mut J) -> Result<Conclusion<T>, J::Error> {
        let supplier = self.supplier;
        if let Some(Dispatch { account, scope, .. }) = &self.order.dispatch {
            let subject = format!("the order {}", self.order.owner);
            let verified = journal.read(supplier.verify_scope(&subject, account.as_deref(), scope.as_ref())).await?;
            if let Err(error) = verified {
                return Ok(Conclusion::Unread(self.report(error)));
            }
        }
        let mut evidence = Evidence::Elapsed;
        loop {
            let saved = self.order.clone();
            let command = self.step(evidence, Instant::now(), Timestamp::now());
            if self.order != saved {
                journal.acknowledge(&self.order).await?;
            }
            evidence = match command {
                Command::Poll(operation) => Evidence::Progress(journal.read(supplier.status(&operation)).await?),
                Command::Observe => Evidence::Report(journal.read(self.intent.observe(supplier, &self.order)).await?),
                Command::Confirm { refusal, after } => {
                    if let Some(pause) = after {
                        journal.sleep(pause, &self.awaited()).await?;
                    }
                    Evidence::Confirmed { report: journal.read(self.intent.observe(supplier, &self.order)).await?, refusal }
                }
                Command::Pause(pause) => {
                    journal.sleep(pause, &self.awaited()).await?;
                    Evidence::Elapsed
                }
                Command::Repeat(pause) => {
                    journal.may_send()?;
                    journal.sleep(pause, &self.awaited()).await?;
                    Evidence::Elapsed
                }
                Command::Submit => {
                    let is_forced = self.order.is_forced();
                    Evidence::Reply(self.submit(journal, is_forced).await?)
                }
                Command::Renew { refusal } => match journal.may_send() {
                    Ok(()) => Evidence::Reply(self.submit(journal, false).await?),
                    Err(_) => return Ok(Conclusion::Refused(refusal)),
                },
                Command::Force { refusal } => {
                    let former = Box::new(self.order.clone());
                    Evidence::Forced { reply: self.submit(journal, true).await?, refusal, former }
                }
                Command::End(conclusion) => return Ok(conclusion),
            };
        }
    }

    async fn submit<J: Journal<T>>(&mut self, journal: &mut J, is_forced: bool) -> Result<Result<Submission, ProviderError>, J::Error> {
        let supplier = self.supplier;
        let account = match (&self.order.dispatch, self.found.as_ref().and_then(|found| found.observed.native_account())) {
            (Some(dispatch), _) => dispatch.account.clone(),
            (None, Some(account)) => Some(account.to_owned()),
            (None, None) => match journal.read(supplier.account()).await? {
                Ok(account) => account,
                Err(error) => return Ok(Err(error)),
            },
        };
        self.dispatch(account, is_forced, Timestamp::now());
        journal.intend(&self.order, self.found.as_ref()).await?;
        if self.is_outdated(Timestamp::now()) {
            return Ok(Err(self.overdue()));
        }
        journal.send(self.intent.submit(supplier, &self.order, self.found.as_ref())).await
    }

    fn dispatch(&mut self, account: Option<String>, is_forced: bool, wall: Timestamp) {
        let differences = self.intent.compare(self.supplier, self.order.owner, is_forced, self.found.as_ref()).differences;
        let is_same = |dispatch: &Dispatch| dispatch.refusal.is_none() && dispatch.submission.is_none() && (dispatch.is_forced, &dispatch.differences) == (is_forced, &differences);
        let repeated = self.order.dispatch.take().filter(is_same);
        self.order.dispatch = repeated.or_else(|| {
            let scope = Some(self.supplier.native_scope(self.found.as_ref().map(|found| &found.location)));
            let target = self.found.as_ref().map(|found| found.identity.clone());
            Some(Dispatch { at: wall, account, scope, target, differences, is_forced, .. })
        });
    }

    // --- [TRANSITIONS]

    fn step(&mut self, evidence: Evidence<T>, now: Instant, wall: Timestamp) -> Command<T> {
        match evidence {
            Evidence::Elapsed => self.look(),
            Evidence::Progress(Ok(progress)) => self.progressed(progress, now),
            Evidence::Report(Ok(Report::Order(Recovery::Object(found)))) => self.appeared(found, now),
            Evidence::Report(Ok(Report::Order(Recovery::Candidate(found)))) => Command::End(Conclusion::Unread(self.report(unproven(self.supplier.provider(), &found)))),
            Evidence::Report(Ok(Report::Order(Recovery::Absent(idempotency)))) => self.absent(idempotency, now, wall),
            Evidence::Report(Ok(Report::Object { found, comparison })) => self.changed(found, &comparison, now),
            Evidence::Progress(Err(error)) | Evidence::Report(Err(error)) => self.unread(error, now),
            Evidence::Confirmed { refusal, report } => self.confirmed(refusal, report, now),
            Evidence::Reply(Ok(submission)) | Evidence::Forced { reply: Ok(submission), .. } => self.accepted(submission, now),
            Evidence::Forced { refusal, former, reply: Err(error) } if error.is_rejected() => {
                self.order = *former;
                refusal.map_or_else(|| self.look(), |refusal| Command::End(Conclusion::Refused(self.report(refusal))))
            }
            Evidence::Reply(Err(error)) | Evidence::Forced { reply: Err(error), .. } => self.unaccepted(error, now),
        }
    }

    fn look(&self) -> Command<T> { if let Stage::Running(operation) = &self.stage { Command::Poll(operation.clone()) } else { Command::Observe } }

    fn progressed(&mut self, progress: Progress, now: Instant) -> Command<T> {
        (self.contact, self.reason) = (Some(now), None);
        self.stage = match progress {
            Progress::Pending { .. } if self.force_in(now) == Some(Duration::ZERO) => return Command::Observe,
            Progress::Pending { after } => return self.wait(after, now),
            Progress::Awaiting(step) => return Command::End(Conclusion::Awaiting(step)),
            Progress::Failed { reason } => Stage::Failed(reason),
            Progress::Ending { .. } => Stage::Ending,
            Progress::Finished => Stage::Accepted,
            Progress::Expired if self.order.submission().is_some_and(|submission| submission.id.is_some()) => Stage::Accepted,
            Progress::Expired => Stage::Unanswered,
        };
        Command::Observe
    }

    fn unread(&mut self, error: ProviderError, now: Instant) -> Command<T> {
        match error.retry_after() {
            _ if let (Stage::Refused(reason), Some(Refusal::Foreign)) = (&self.stage, error.refusal()) => self.renew(reason.clone()),
            None if error.refusal() != Some(Refusal::Absent) || !self.is_recent(now) => Command::End(Conclusion::Unread(self.report(error))),
            after => {
                self.reason = Some(error);
                Command::Pause(self.backoff.after(after))
            }
        }
    }

    // --- [REPLIES]

    fn accepted(&mut self, submission: Submission, now: Instant) -> Command<T> {
        if !matches!(self.stage, Stage::Repeating) {
            self.backoff = PollingBackoff::from(self.supplier.limits().pauses);
        }
        self.stage = submission.operation.clone().map_or(Stage::Accepted, Stage::Running);
        (self.sent, self.contact, self.reason) = (Sent::Here, Some(now), None);
        if let Some(dispatch) = &mut self.order.dispatch {
            dispatch.submission = Some(submission);
        }
        self.look()
    }

    fn unaccepted(&mut self, error: ProviderError, now: Instant) -> Command<T> {
        let is_creation = matches!(self.intent, Intent::Create(_));
        match error {
            unsent if !self.order.is_sent() => Command::End(Conclusion::Unread(unsent)),
            lost if !lost.is_rejected() => {
                (self.stage, self.sent, self.contact, self.reason) = (Stage::Unanswered, Sent::Here, Some(now), Some(lost));
                Command::Observe
            }
            refusal if is_creation => Command::Confirm { refusal, after: None },
            refusal => self.declined(refusal),
        }
    }

    fn confirmed(&mut self, refusal: ProviderError, report: Result<Report<T>, ProviderError>, now: Instant) -> Command<T> {
        let is_first = self.sent == Sent::Never;
        match report {
            Ok(Report::Order(Recovery::Object(found))) => self.appeared(found, now),
            Ok(Report::Order(Recovery::Candidate(found))) => Command::End(Conclusion::Unread(unproven(self.supplier.provider(), &found).unconfirmed())),
            Ok(Report::Order(Recovery::Absent(_)) | Report::Object { .. }) if is_first => Command::End(Conclusion::Refused(refusal)),
            Err(error) if is_first && error.refusal() == Some(Refusal::Foreign) => Command::End(Conclusion::Refused(refusal)),
            Err(error) if let after @ Some(_) = error.retry_after() => Command::Confirm { refusal, after: Some(self.backoff.after(after)) },
            Ok(_) | Err(_) => {
                if let Some(dispatch) = &mut self.order.dispatch {
                    dispatch.refusal = is_first.then(|| error::Report::new(&refusal).to_string());
                }
                Command::End(Conclusion::Unread(refusal.unconfirmed()))
            }
        }
    }

    fn declined(&mut self, error: ProviderError) -> Command<T> {
        let is_declined = error.refusal().is_some() || error.status().is_some_and(|status| matches!(status.as_u16(), 400 | 405 | 409 | 422 | 501));
        match self.force_after.take_if(|_| is_declined) {
            Some(_) => Command::Force { refusal: Some(error) },
            None => Command::End(Conclusion::Refused(self.report(error))),
        }
    }

    // --- [CREATIONS]

    fn appeared(&mut self, found: Observation<T>, now: Instant) -> Command<T> {
        (self.contact, self.reason) = (Some(now), None);
        if let Some(Dispatch { submission, .. }) = &mut self.order.dispatch
            && submission.as_ref().is_none_or(|submission| submission.id.is_none())
        {
            *submission = Some(Submission::new(&found.identity.id, None));
        }
        let reported = if let Stage::Failed(reason) = &self.stage { Some(reason) } else { found.failure.as_ref().filter(|_| !found.ready) };
        match reported.cloned() {
            Some(reason) => Command::End(Conclusion::Failed { reason, object: Some(found) }),
            None if found.ready => Command::End(Conclusion::Settled(Some(found))),
            None => {
                (self.stage, self.found) = (Stage::Observed, Some(found));
                self.wait(None, now)
            }
        }
    }

    fn absent(&mut self, idempotency: Idempotency, now: Instant, wall: Timestamp) -> Command<T> {
        self.found = None;
        let is_repeatable = self.order.repeats(idempotency, wall);
        match &self.stage {
            Stage::Unsent => Command::Submit,
            Stage::Refused(reason) => self.renew(reason.clone()),
            Stage::Repeating if is_repeatable => Command::Submit,
            Stage::Unanswered if is_repeatable => self.repeat(),
            Stage::Failed(reason) => Command::End(Conclusion::Failed { reason: reason.clone(), object: None }),
            _ if self.is_recent(now) => self.wait(None, now),
            Stage::Observed | Stage::Ending => Command::End(Conclusion::Failed { reason: "the supplier no longer reports the object".to_owned(), object: None }),
            Stage::Unanswered | Stage::Repeating | Stage::Running(_) | Stage::Accepted => Command::End(Conclusion::Unresolved(self.overdue())),
        }
    }

    fn renew(&mut self, reason: String) -> Command<T> {
        self.sent = Sent::Never;
        Command::Renew { refusal: ProviderError::sdk(self.supplier.provider(), "take the order")(reason) }
    }

    // --- [CHANGES]

    fn changed(&mut self, found: Option<Observation<T>>, comparison: &Comparison, now: Instant) -> Command<T> {
        let is_next = self.order.dispatch.as_ref().is_none_or(|dispatch| dispatch.differences != comparison.differences);
        self.found = found;
        match (&self.stage, comparison.status()) {
            (_, SyncStatus::Synced) | (Stage::Ending, _) => Command::End(Conclusion::Settled(self.found.take())),
            (Stage::Failed(reason), _) => match self.force_after.take() {
                Some(_) => Command::Force { refusal: None },
                None => Command::End(Conclusion::Failed { reason: reason.clone(), object: None }),
            },
            (Stage::Running(_), _) | (_, SyncStatus::Progressing) | (Stage::Accepted, SyncStatus::Refused(Refusal::State(_))) => self.wait(None, now),
            (Stage::Unanswered | Stage::Repeating, SyncStatus::Refused(Refusal::State(_))) if self.is_recent(now) => self.wait(None, now),
            (_, SyncStatus::Refused(reason)) => self.declined(self.refuse(reason)),
            (Stage::Unsent | Stage::Refused(_) | Stage::Repeating, SyncStatus::OutOfSync) => Command::Submit,
            (Stage::Unanswered | Stage::Accepted, SyncStatus::OutOfSync) if is_next => Command::Submit,
            (Stage::Unanswered, SyncStatus::OutOfSync) => self.repeat(),
            (Stage::Accepted, SyncStatus::OutOfSync) if self.sent == Sent::Earlier && !self.is_recent(now) => Command::Submit,
            (Stage::Accepted | Stage::Observed, SyncStatus::OutOfSync) => self.wait(None, now),
        }
    }

    // --- [TIME]

    fn repeat(&mut self) -> Command<T> {
        self.stage = Stage::Repeating;
        Command::Repeat(self.backoff.after(self.reason.as_ref().and_then(ProviderError::retry_after)))
    }

    fn wait(&mut self, asked: Option<Duration>, now: Instant) -> Command<T> {
        match self.force_in(now) {
            Some(Duration::ZERO) => {
                self.force_after = None;
                Command::Force { refusal: None }
            }
            left => Command::Pause(self.backoff.within(asked, self.limit.saturating_sub(now.duration_since(self.begun))).min(left.unwrap_or(Duration::MAX))),
        }
    }

    fn force_in(&self, now: Instant) -> Option<Duration> { self.force_after.map(|after| after.saturating_sub(now.duration_since(self.begun))) }

    fn is_recent(&self, now: Instant) -> bool { self.contact.is_some_and(|contact| now.duration_since(contact) < self.supplier.limits().propagation) }

    fn is_outdated(&self, wall: Timestamp) -> bool { self.sent != Sent::Never && matches!(self.intent, Intent::Create(_)) && !self.order.repeats(self.supplier.guarantees().idempotency, wall) }

    // --- [FAILURES]

    fn refuse(&self, refusal: Refusal) -> ProviderError {
        let provider = self.supplier.provider();
        match &self.found {
            Some(found) => provider.refuse(&found.identity.id, refusal),
            None => provider.refuse(format_args!("the {} of {}", T::KIND, self.order.owner), refusal),
        }
    }

    const fn pending(&self) -> &'static str {
        match (&self.intent, &self.found) {
            (_, None) => "the supplier does not show it",
            (Intent::Create(_), Some(_)) => "it is not ready yet",
            (Intent::Adopt { .. } | Intent::Release(_) | Intent::Change { .. } | Intent::Remove(_), Some(_)) => "the supplier has not confirmed the change",
        }
    }

    fn awaited(&self) -> String {
        let changing = self.order.dispatch.iter().filter(|_| matches!(self.intent, Intent::Change { .. })).flat_map(|dispatch| &dispatch.differences);
        match (&self.reason, &self.stage) {
            (Some(error), _) => error::Report::new(error).to_string(),
            (None, Stage::Running(_)) => "the supplier still works on it".to_owned(),
            (None, _) => format!("{}{}", self.pending(), changing.format_with(" and", |difference, out| out(&format_args!(" of {}", difference.field)))),
        }
    }

    fn overdue(&mut self) -> ProviderError {
        let error = self.reason.take().unwrap_or_else(|| self.refuse(Refusal::State(self.pending())));
        self.report(error)
    }

    fn report(&self, error: ProviderError) -> ProviderError {
        match self.sent {
            Sent::Never => error,
            Sent::Earlier | Sent::Here => error.unconfirmed(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> dyn Supplier<T> + '_ {
    pub(crate) async fn reconcile(&self, intent: Intent<'_, '_, T>, order: Order, action: &'static str, mut deadline: Deadline) -> Result<Observation<T>, ProviderError> {
        let mut reconciliation = Reconciliation::new(self, intent, order, deadline.left());
        let failed = |reason: String| ProviderError::sdk(self.provider(), action)(reason).unconfirmed();
        match reconciliation.run(&mut deadline).await {
            Ok(Conclusion::Settled(Some(found))) => Ok(found),
            Ok(Conclusion::Settled(None)) => Err(reconciliation.refuse(Refusal::Absent)),
            Ok(Conclusion::Refused(error) | Conclusion::Unresolved(error) | Conclusion::Unread(error)) => Err(error),
            Ok(Conclusion::Failed { reason, object: Some(found) }) => Err(failed(format!("{} {}: {reason}", T::KIND, found.identity.id))),
            Ok(Conclusion::Failed { reason, object: None } | Conclusion::Awaiting(reason)) => Err(failed(reason)),
            Err(_) => Err(reconciliation.overdue()),
        }
    }

    async fn ordered(&self, request: &T::Request<'_>, order: &Order) -> Result<Recovery<T>, ProviderError> {
        let (provider, Guarantees { ownership, idempotency }) = (self.provider(), self.guarantees());
        let recovery = match order.object() {
            None => self.recover(request, order.owner).await?,
            Some(id) => match self.read(Lookup::Id(id)).await? {
                Some(found) if found.owner.is_none() && ownership == Ownership::Writable => Recovery::Absent(idempotency),
                Some(found) if !self.owns(&found, Some(order.owner)) => return Err(provider.refuse(id, Refusal::Foreign)),
                found => found.map_or(Recovery::Absent(idempotency), Recovery::Object),
            },
        };
        let is_placed = |found: &Observation<T>| order.dispatch.as_ref().is_none_or(|dispatch| found.in_scope(provider, dispatch.account.as_deref(), dispatch.scope.as_ref()));
        match recovery {
            Recovery::Object(found) if !is_placed(&found) => Err(provider.refuse(&found.identity.id, Refusal::Replaced)),
            recovery => Ok(recovery),
        }
    }
}
