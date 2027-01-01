use core::{mem, time::Duration};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::Instant;
use uuid::Uuid;

use crate::comparison::{Comparison, Difference, SyncStatus};
use crate::errors::{ProviderError, Refusal, Status};
use crate::operations::{Operation, Progress};
use crate::orders::{Act, Awaiting, Conclusion, Dispatch, Evidence, Intent, Journal, Order, Reply, Stage, Submission};
use crate::polling::{Deadline, PollingBackoff};
use crate::resource::{Identity, Lookup, ObjectReference, Observation, Ownership, Resource};
use crate::supplier::Supplier;

// --- [TYPES] ---------------------------------------------------------------------------

struct Sight<T> {
    progress: Option<Progress>,
    found: Option<Observation<T>>,
    comparison: Comparison,
    account: Option<String>,
}

enum Next<T> {
    Look,
    Wait(Option<Duration>),
    Send(Dispatch),
    End(Conclusion<T>),
}

enum Force {
    Spent,
    Due(Timestamp),
    Taken(Option<ProviderError>),
}

struct Reconciliation<'call, 'input, T: Resource> {
    supplier: &'call dyn Supplier<T>,
    intent: Intent<'call, 'input, T>,
    order: &'call mut Order,
    evidence: Option<Evidence<'call>>,
    found: Option<Observation<T>>,
    was_seen: bool,
    refusal: Option<ProviderError>,
    reason: Option<ProviderError>,
    began: (Timestamp, Instant),
    heard: Option<Timestamp>,
    force: Force,
    pauses: PollingBackoff,
}

impl<'call, 'input, T: Resource> Reconciliation<'call, 'input, T> {
    fn new(supplier: &'call dyn Supplier<T>, intent: Intent<'call, 'input, T>, order: &'call mut Order, evidence: Option<Evidence<'call>>, left: Duration) -> Self {
        let began = (Timestamp::now(), Instant::now());
        let force = match (intent, evidence) {
            _ if order.is_forced() => Force::Taken(None),
            (Intent::Change { forced: Some(_), .. }, None) => Force::Due(began.0.checked_add(left / 2).unwrap_or(Timestamp::MAX)),
            (Intent::Create(_) | Intent::Adopt { .. } | Intent::Release(_) | Intent::Change { .. } | Intent::Remove(_), _) => Force::Spent,
        };
        let (heard, pauses) = (order.sent(), PollingBackoff::from(supplier.limits().pauses));
        Self { supplier, intent, order, evidence, found: None, was_seen: false, refusal: None, reason: None, began, heard, force, pauses }
    }

    async fn run<J: Journal<T>>(&mut self, journal: &mut J) -> Result<Conclusion<T>, J::Error> {
        let (subject, (account, scope)) = (format!("the order {}", self.order.id), self.order.place());
        if let Err(error) = journal.read(self.supplier.verify_scope(&subject, account, scope)).await? {
            return Ok(Conclusion::Unread(self.report(error)));
        }
        loop {
            let sight = journal.read(self.look()).await?;
            let (saved, now) = (self.order.clone(), self.now());
            let next = match sight {
                Ok(sight) => self.decide(sight, now),
                Err(error) => self.unread(error, now),
            };
            let next = self.escalate(next, now);
            if *self.order != saved {
                journal.save(self.order).await?;
            }
            match next {
                Next::Look => {}
                Next::Wait(asked) => self.pause(asked, journal).await?,
                Next::Send(dispatch) => self.send(dispatch, journal).await?,
                Next::End(conclusion) => return self.conclude(conclusion, journal).await,
            }
        }
    }

    // --- [EFFECTS]

    async fn look(&self) -> Result<Sight<T>, ProviderError> {
        let (supplier, order) = (self.supplier, &*self.order);
        let progress = OptionFuture::from(self.operation().map(|operation| supplier.status(operation))).await.transpose()?;
        if let Some(Progress::Pending { .. }) = progress {
            return Ok(Sight { progress, found: None, comparison: Comparison::default(), account: None });
        }
        let found = match self.intent {
            Intent::Create(request) => match self.ordered(request).await {
                Err(error) if matches!(order.reply(), Some(Reply::Refused { .. })) && error.refusal() == Some(Refusal::Foreign) => None,
                found => found?,
            },
            Intent::Adopt { id, immutable, .. } => {
                let known = order.target().cloned().or_else(|| Some(Identity { id: id.to_owned(), immutable: immutable?.to_owned() }));
                let found = match known {
                    Some(identity) => supplier.recorded(&order.reference::<T>(identity, None)).await?,
                    None => supplier.read(Lookup::Id(id)).await?,
                };
                Some(found.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent))?)
            }
            Intent::Release(object) if object.owner.is_some() && supplier.guarantees().ownership == Ownership::Writable =>
                supplier.lookup(object).await?.filter(|found| supplier.conflict(object, found).is_none()),
            Intent::Release(_) => None,
            Intent::Change { object, .. } => Some(supplier.require(object).await?),
            Intent::Remove(object) => match supplier.recorded(object).await {
                Err(error) if order.stage != Stage::Unsent && matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            },
        };
        let comparison = self.intent().compare(supplier, found.as_ref(), order.id);
        let account = match order.place().0.or_else(|| found.as_ref()?.observed.native_account()) {
            None if comparison.status() == SyncStatus::OutOfSync => supplier.account().await?,
            known => known.map(str::to_owned),
        };
        Ok(Sight { progress, found, comparison, account })
    }

    async fn ordered(&self, request: &T::Request<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        let (supplier, order) = (self.supplier, &*self.order);
        let identified = if let Some(Evidence::Object(id)) = self.evidence { Some(id) } else { None };
        let found = match order.native_id().or(identified) {
            None => supplier.confirm(Lookup::Owner(order.id), supplier.find_order(request, order.id).await?)?,
            Some(id) => supplier.read(Lookup::Id(id)).await?.filter(|found| found.owner.is_some() || supplier.guarantees().ownership != Ownership::Writable),
        };
        found.map(|found| supplier.verify(&order.reference::<T>(found.identity.clone(), Some(order.id)), found)).transpose()
    }

    async fn send<J: Journal<T>>(&mut self, dispatch: Dispatch, journal: &mut J) -> Result<(), J::Error> {
        let (is_repeated, was_forced) = (self.order.is_unanswered(), self.order.is_forced());
        let former = mem::replace(&mut self.order.stage, Stage::Sent(dispatch));
        journal.intend(self.order, self.found.as_ref()).await?;
        if is_repeated && !self.is_harmless(self.now()) {
            return Ok(());
        }
        let intent = self.intent();
        let answer = journal.send(intent.send(self.supplier, self.found.as_ref(), self.order.id)).await?;
        let now = self.now();
        match answer {
            Ok(submission) => {
                self.hear(now);
                self.order.answer(Reply::Accepted { submission, awaiting: None });
                if !is_repeated {
                    self.pauses = PollingBackoff::from(self.supplier.limits().pauses);
                }
            }
            Err(lost) if !lost.is_rejected() => {
                let after = lost.retry_after();
                (self.heard, self.reason) = (Some(now), Some(lost));
                return self.pause(after, journal).await;
            }
            Err(refusal) => match mem::replace(&mut self.force, Force::Spent) {
                Force::Taken(first) if !was_forced => (self.refusal, self.order.stage) = (first, former),
                force => {
                    self.force = force;
                    if !is_repeated || self.order.act != Act::Create {
                        self.order.answer(Reply::Refused { reason: Report::new(&refusal).to_string() });
                    }
                    self.refusal = Some(if former == Stage::Unsent { refusal } else { refusal.unconfirmed() });
                }
            },
        }
        journal.save(self.order).await
    }

    async fn pause<J: Journal<T>>(&mut self, asked: Option<Duration>, journal: &mut J) -> Result<(), J::Error> {
        let due = if let Force::Due(due) = self.force { Duration::try_from(due.duration_since(self.now())).ok().filter(|left| !left.is_zero()) } else { None };
        let pause = self.pauses.within(asked, journal.time_left()).min(due.unwrap_or(Duration::MAX));
        journal.sleep(pause, &self.awaited()).await
    }

    async fn conclude<J: Journal<T>>(&mut self, conclusion: Conclusion<T>, journal: &mut J) -> Result<Conclusion<T>, J::Error> {
        let (acquired, failure) = match &conclusion {
            Conclusion::Awaiting(_) | Conclusion::Unresolved(_) | Conclusion::Unread(_) => return Ok(conclusion),
            Conclusion::Settled(_) if self.order.object().is_some() => return Ok(conclusion),
            Conclusion::Settled(found) => (found.as_ref().filter(|_| matches!(self.order.act, Act::Create | Act::Adopt)), None),
            Conclusion::Failed(reason) => (self.found.as_ref().filter(|_| self.order.act == Act::Create), Some(reason.clone())),
            Conclusion::Refused(_) => (None, None),
        };
        self.order.stage = match acquired {
            None => Stage::Ended,
            Some(found) => match journal.read(self.supplier.record(found, Some(self.order.id))).await? {
                Ok(object) => Stage::Acquired { sent: self.order.sent(), object, failure },
                Err(error) => return Ok(Conclusion::Unread(self.report(error))),
            },
        };
        journal.save(self.order).await?;
        Ok(conclusion)
    }

    // --- [DECISIONS]

    fn decide(&mut self, Sight { progress, found, comparison, account }: Sight<T>, now: Timestamp) -> Next<T> {
        let is_creation = self.order.act == Act::Create;
        let is_shown = is_creation && found.is_some();
        if let (Stage::Sent(dispatch), Some(progress)) = (&mut self.order.stage, &progress) {
            dispatch.reply = dispatch.reply.take().and_then(|reply| reply.after(progress, now));
        }
        if let Some(found) = found.as_ref().filter(|_| is_creation && self.order.native_id().is_none() && self.order.operation().is_none()) {
            self.order.answer(Reply::Accepted { submission: Submission::new(&found.identity.id, ()), awaiting: None });
        }
        if progress.is_some() || is_shown {
            self.hear(now);
        }
        (self.found, self.was_seen) = (found, self.was_seen || is_shown);
        let is_over = !is_creation && !self.order.is_open() && self.order.stage != Stage::Unsent;
        match (progress, comparison.status()) {
            (Some(Progress::Pending { after }), _) => Next::Wait(after),
            (Some(Progress::Failed { reason }), _) if is_creation => Next::End(Conclusion::Failed(reason)),
            (Some(Progress::Awaiting(step)), _) if is_shown => Next::End(Conclusion::Awaiting(step)),
            (_, SyncStatus::Synced) => Next::End(Conclusion::Settled(self.found.take())),
            (..) if is_over => Next::End(Conclusion::Settled(self.found.take())),
            (Some(Progress::Failed { reason }), _) => Next::End(Conclusion::Failed(reason)),
            (Some(Progress::Awaiting(step)), _) => self.unseen(Conclusion::Awaiting(step)),
            (_, SyncStatus::Progressing) if is_creation && let Some(reason) = self.found.as_ref().and_then(Observation::failure) => Next::End(Conclusion::Failed(reason.to_owned())),
            (_, SyncStatus::Progressing) => Next::Wait(None),
            (Some(Progress::Expired), SyncStatus::OutOfSync) if self.order.is_unanswered() => Next::Wait(None),
            (_, SyncStatus::Refused(Refusal::State(_))) if self.order.is_open() && self.is_recent(now) => Next::Wait(None),
            (_, SyncStatus::Refused(refusal)) => Next::End(Conclusion::Refused(self.report(self.refuse(refusal)))),
            (_, SyncStatus::OutOfSync) => self.ask(comparison.differences, account, now),
        }
    }

    fn ask(&mut self, differences: Vec<Difference>, account: Option<String>, now: Timestamp) -> Next<T> {
        let is_next = self.order.dispatch().is_some_and(|dispatch| (dispatch.is_forced, &dispatch.differences) != (self.is_forced(), &differences));
        let is_unknown = self.order.act == Act::Create && self.order.is_unanswered();
        if let Some(refusal) = self.refusal.take_if(|_| !is_unknown).filter(|_| !is_next) {
            return Next::End(Conclusion::Refused(refusal));
        }
        match &self.order.stage {
            Stage::Unsent
                if let Intent::Create(request) = self.intent
                    && let Err(refusal) = self.supplier.review(request) =>
                Next::End(Conclusion::Refused(refusal)),
            stage if is_next || *stage == Stage::Unsent || self.may_repeat(now) => {
                let (at, found) = (self.order.sent().filter(|_| is_unknown).unwrap_or_else(Timestamp::now), self.found.as_ref());
                let scope = Some(self.supplier.native_scope(found.map(|found| &found.location)));
                Next::Send(Dispatch { at, account, scope, target: found.map(|found| found.identity.clone()), differences, is_forced: self.is_forced(), .. })
            }
            _ if self.is_recent(now) && (is_unknown || !self.order.is_unanswered()) => Next::Wait(None),
            Stage::Sent(Dispatch { reply: Some(Reply::Refused { reason }), .. }) => Next::End(Conclusion::Refused(ProviderError::sdk(self.supplier.provider(), "take the order")(reason.clone()))),
            Stage::Sent(_) if !self.was_seen => {
                let overdue = self.overdue();
                self.unseen(Conclusion::Unresolved(overdue))
            }
            Stage::Unsent | Stage::Sent(_) | Stage::Acquired { .. } | Stage::Ended => Next::End(Conclusion::Failed("the supplier no longer reports the object".to_owned())),
        }
    }

    fn unread(&mut self, error: ProviderError, now: Timestamp) -> Next<T> {
        let (after, cause) = (error.retry_after(), error.refusal());
        if after.is_some() || cause == Some(Refusal::Absent) && self.is_recent(now) {
            self.reason = Some(error);
            return Next::Wait(after);
        }
        match self.refusal.take_if(|_| cause != Some(Refusal::Unproven)) {
            Some(refusal) => Next::End(Conclusion::Unread(refusal.unconfirmed())),
            None if matches!(cause, Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign)) => self.unseen(Conclusion::Unread(self.report(error))),
            None => Next::End(Conclusion::Unread(self.report(error))),
        }
    }

    fn unseen(&mut self, conclusion: Conclusion<T>) -> Next<T> {
        match self.evidence {
            Some(Evidence::Nothing(reason)) if self.order.is_open() => {
                self.found = None;
                Next::End(Conclusion::Failed(reason.to_owned()))
            }
            Some(Evidence::Unknown | Evidence::Object(_) | Evidence::Nothing(_)) | None => Next::End(conclusion),
        }
    }

    fn escalate(&mut self, next: Next<T>, now: Timestamp) -> Next<T> {
        let Force::Due(due) = self.force else { return next };
        let refusal = match next {
            Next::Wait(_) if due <= now => None,
            Next::End(Conclusion::Failed(_)) => None,
            Next::End(Conclusion::Refused(error)) if matches!(error.status(), Status::Conflict | Status::Locked | Status::Unsupported | Status::Invalid) => Some(error),
            next => return next,
        };
        self.force = Force::Taken(refusal);
        Next::Look
    }

    // --- [RULES]

    fn may_repeat(&self, now: Timestamp) -> bool {
        let (is_over, is_given_up) = (!self.is_recent(now), matches!(self.evidence, Some(Evidence::Nothing(_))));
        self.refusal.is_none()
            && match self.order.reply() {
                None => self.order.is_open() && !is_given_up && self.is_harmless(now),
                Some(Reply::Refused { .. }) => self.evidence.is_none() && (is_over || self.is_harmless(now)),
                Some(Reply::Accepted { .. }) => is_over && !is_given_up && self.order.act != Act::Create,
            }
    }

    fn is_harmless(&self, now: Timestamp) -> bool {
        let elapsed = self.order.sent().and_then(|sent| Duration::try_from(now.duration_since(sent)).ok());
        self.order.act != Act::Create || elapsed.is_some_and(|elapsed| self.supplier.guarantees().idempotency.repeats(elapsed))
    }

    fn is_recent(&self, now: Timestamp) -> bool {
        let is_overdue = self.order.dispatch().is_some_and(|dispatch| dispatch.is_overdue);
        !is_overdue && self.heard.is_some_and(|heard| heard.checked_add(self.supplier.limits().propagation).is_ok_and(|shown| now < shown))
    }

    fn now(&self) -> Timestamp {
        let ((wall, start), now) = (self.began, Timestamp::now());
        wall.checked_add(start.elapsed()).map_or(now, |passed| passed.max(now))
    }

    fn hear(&mut self, now: Timestamp) { (self.heard, self.reason) = (Some(now), None); }
    const fn is_forced(&self) -> bool { matches!(self.force, Force::Taken(_)) }
    const fn intent(&self) -> Intent<'call, 'input, T> { if self.is_forced() { self.intent.forced() } else { self.intent } }
    fn operation(&self) -> Option<&Operation> { self.order.operation().filter(|_| self.order.is_forced() == self.is_forced()) }

    // --- [FAILURES]

    fn refuse(&self, refusal: Refusal) -> ProviderError {
        let provider = self.supplier.provider();
        match &self.found {
            Some(found) => provider.refuse(&found.identity.id, refusal),
            None => provider.refuse(format_args!("the {} of {}", T::KIND, self.order.id), refusal),
        }
    }

    fn report(&self, error: ProviderError) -> ProviderError { if self.order.stage == Stage::Unsent { error } else { error.unconfirmed() } }

    const fn pending(&self) -> &'static str {
        match (self.order.act, &self.found) {
            (_, None) => "the supplier does not show it",
            (Act::Create, Some(_)) => "it is not ready yet",
            (Act::Adopt | Act::Release | Act::Change | Act::Remove, Some(_)) => "the supplier has not confirmed the change",
        }
    }

    fn awaited(&self) -> String {
        let changing = self.order.dispatch().filter(|_| self.order.act == Act::Change).into_iter().flat_map(|dispatch| &dispatch.differences);
        match (self.refusal.as_ref().or(self.reason.as_ref()), self.operation()) {
            (Some(error), _) => Report::new(error).to_string(),
            (None, Some(_)) => "the supplier still works on it".to_owned(),
            (None, None) => format!("{}{}", self.pending(), changing.format_with(" and", |difference, out| out(&format_args!(" of {}", difference.field)))),
        }
    }

    fn overdue(&mut self) -> ProviderError {
        if let Stage::Sent(dispatch) = &mut self.order.stage {
            dispatch.is_overdue = true;
        }
        let error = self.refusal.take().or_else(|| self.reason.take()).unwrap_or_else(|| self.refuse(Refusal::State(self.pending())));
        self.report(error)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> dyn Supplier<T> + '_ {
    pub async fn order(&self, request: &T::Request<'_>, owner: Uuid, earlier: Option<Duration>, within: Duration) -> Result<(ObjectReference, Observation<T>), ProviderError> {
        let deadline = Deadline::after(within);
        let (object, found) = self.acquire(Intent::Create(request), owner, earlier, within).await?;
        let Some(change) = T::completion(request) else { return Ok((object, found)) };
        let completed = self.change(&object, &change, Uuid::new_v5(&owner, T::KIND.as_bytes()), deadline.left()).await.map_err(ProviderError::unconfirmed)?;
        Ok((object, completed))
    }

    pub async fn adopt(&self, found: &Observation<T>, owner: Uuid, lost: Option<Uuid>, within: Duration) -> Result<(ObjectReference, Observation<T>), ProviderError> {
        let Identity { id, immutable } = &found.identity;
        self.acquire(Intent::Adopt { id, immutable: Some(immutable), lost }, owner, None, within).await
    }

    pub async fn change(&self, object: &ObjectReference, change: &T::Change<'_>, request: Uuid, within: Duration) -> Result<Observation<T>, ProviderError> {
        let (_, found) = self.complete(Intent::Change { object, change, forced: None }, request, None, within).await?;
        found.ok_or_else(|| self.provider().refuse(&object.identity.id, Refusal::Absent).unconfirmed())
    }

    pub async fn release(&self, object: &ObjectReference, within: Duration) -> Result<(), ProviderError> { self.complete(Intent::Release(object), Uuid::new_v4(), None, within).await.map(drop) }

    pub async fn remove(&self, object: &ObjectReference, request: Uuid, within: Duration) -> Result<Option<Observation<T>>, ProviderError> {
        self.complete(Intent::Remove(object), request, None, within).await.map(|(_, found)| found)
    }

    pub async fn reconcile<J: Journal<T>>(&self, intent: Intent<'_, '_, T>, order: &mut Order, evidence: Option<Evidence<'_>>, journal: &mut J) -> Result<Conclusion<T>, J::Error> {
        Reconciliation::new(self, intent, order, evidence, journal.time_left()).run(journal).await
    }

    async fn acquire(&self, intent: Intent<'_, '_, T>, owner: Uuid, earlier: Option<Duration>, within: Duration) -> Result<(ObjectReference, Observation<T>), ProviderError> {
        let (order, found) = self.complete(intent, owner, earlier, within).await?;
        order.object().cloned().zip(found).ok_or_else(|| ProviderError::incomplete(self.provider(), format_args!("the {} of {owner}", T::KIND)).unconfirmed())
    }

    async fn complete(&self, intent: Intent<'_, '_, T>, id: Uuid, earlier: Option<Duration>, within: Duration) -> Result<(Order, Option<Observation<T>>), ProviderError> {
        let (action, mut deadline) = (format!("{} the {}", Act::from(&intent), T::KIND), Deadline::after(within));
        let mut order = intent.order(id).map_err(ProviderError::sdk(self.provider(), action.clone()))?;
        if let Some(elapsed) = earlier {
            let at = Timestamp::now().checked_sub(elapsed).unwrap_or(Timestamp::MIN);
            order.stage = Stage::Sent(Dispatch { at, differences: intent.compare(self, None, id).differences, .. });
        }
        let mut reconciliation = Reconciliation::new(self, intent, &mut order, None, within);
        match reconciliation.run(&mut deadline).await {
            Ok(Conclusion::Settled(found)) => match reconciliation.reason.take_if(|told| matches!(told.refusal(), Some(Refusal::State(_)))) {
                Some(told) => Err(told),
                None => Ok((order, found)),
            },
            Ok(Conclusion::Refused(error) | Conclusion::Unresolved(error) | Conclusion::Unread(error)) => Err(error),
            Ok(Conclusion::Failed(reason) | Conclusion::Awaiting(reason)) => {
                let action = [Some(action.as_str()), order.native_id()].into_iter().flatten().join(" ");
                Err(ProviderError::sdk(self.provider(), action)(reason).unconfirmed())
            }
            Err(_) => Err(reconciliation.overdue()),
        }
    }
}

impl Reply {
    fn after(self, progress: &Progress, now: Timestamp) -> Option<Self> {
        let Self::Accepted { submission: Submission { id, operation }, awaiting } = self else { return Some(self) };
        let awaiting = match progress {
            Progress::Awaiting(step) => Some(awaiting.filter(|told| told.step == *step).unwrap_or_else(|| Awaiting { since: now, step: step.clone() })),
            Progress::Expired if id.is_none() => return None,
            Progress::Finished | Progress::Expired => return Some(Self::Accepted { submission: Submission { id, operation: Operation::default() }, awaiting: None }),
            Progress::Pending { .. } | Progress::Failed { .. } => None,
        };
        Some(Self::Accepted { submission: Submission { id, operation }, awaiting })
    }
}
