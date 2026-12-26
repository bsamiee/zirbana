use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{
    CONCURRENT_READS, Identity, Lookup, NativeScope, Observation, Operation, PollingBackoff, Progress, Provider, ProviderError, Recorded, Refusal, Replay, Resource, Standing, Submission, Supplier,
    is_same,
};

use crate::execution::{ChangeError, Failure, Fault, Pending, Step};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Native = PartialEq + Resource + Serialize where for<'input> <Self as Resource>::Request<'input>: Clone;

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    call: usize,
    sent: Option<Timestamp> = None,
    account: Option<String> = None,
    scope: Option<NativeScope> = None,
    submission: Option<Submission> = None,
    #[serde(default)]
    forced: bool = false,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<Identity> = None,
    object: Option<Recorded> = None,
    failure: Option<String> = None,
}

impl Receipt {
    fn repeats(&self, replay: Replay, wall: Timestamp) -> bool { self.sent.is_some_and(|sent| replay.repeats(Duration::try_from(wall.duration_since(sent)).unwrap_or(Duration::MAX))) }

    fn acquired<T: Native>(&self, supplier: &dyn Supplier<T>, owner: Uuid, found: &Observation<T>) -> Recorded {
        let account = found.observed.native_account().map(str::to_owned).or_else(|| self.account.clone()).or_else(|| self.object.as_ref()?.account.clone());
        Recorded { identity: found.identity.clone(), owner: Some(owner), account, scope: Some(supplier.native_scope(Some(&found.location))) }
    }

    fn target(&self, owner: Option<Uuid>) -> Option<Recorded> { Some(Recorded { identity: self.target.clone()?, owner, account: self.account.clone(), scope: self.scope.clone() }) }
}

#[derive(Debug, Default)]
pub(crate) struct Calls {
    pub(crate) next: Option<usize> = Some(0),
    acquired: Option<(Acquisition, Recorded)>,
}

#[derive(Debug, Clone, Copy)]
enum Acquisition {
    Adopted,
    Created,
}

// --- [MUTATIONS]

enum Mutation<'input, T: Resource> {
    Create(T::Request<'input>),
    Adopt { id: &'input str, lost: Option<Uuid> },
    Release(&'input Recorded),
    Update { held: &'input Recorded, change: T::Change<'input>, forced: Option<T::Change<'input>> },
    Remove(&'input Recorded),
}

impl<T: Native> Mutation<'_, T> {
    async fn observe(&self, supplier: &dyn Supplier<T>, request: Uuid, receipt: &Receipt) -> Result<(Option<Observation<T>>, Standing), ProviderError> {
        Ok(match self {
            Self::Create(input) => {
                let found = match (&receipt.object, receipt.submission.as_ref().and_then(|submission| submission.id.as_deref())) {
                    (Some(object), _) => supplier.recorded(object).await?,
                    (_, Some(id)) => match supplier.read(Lookup::Id(id)).await? {
                        Some(found) if found.owner.is_none() && supplier.marks() => None,
                        Some(found) if !supplier.owns(&found, Some(request)) => return Err(supplier.provider().refuse(id, Refusal::Foreign)),
                        found => found,
                    },
                    (_, None) => supplier.made(input, request).await?,
                };
                let standing = found.as_ref().map_or(Standing::Differs, |found| if found.ready { Standing::Settled } else { Standing::Underway });
                (found, standing)
            }
            Self::Adopt { id, .. } => {
                let found = match (receipt.target(None), receipt.object.as_ref()) {
                    (Some(target), _) => supplier.require(&target).await?,
                    (None, Some(object)) => supplier.require(object).await?,
                    (None, None) => supplier.read(Lookup::Id(id)).await?.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent))?,
                };
                let standing = if supplier.owns(&found, Some(request)) { Standing::Settled } else { Standing::Differs };
                (Some(found), standing)
            }
            Self::Release(held) => {
                let found = supplier.marked(held).await?;
                let standing = if found.is_some() { Standing::Differs } else { Standing::Settled };
                (found, standing)
            }
            Self::Update { held, change, .. } => {
                let found = supplier.require(held).await?;
                let standing = T::compare(&found, change, supplier.provider());
                (Some(found), standing)
            }
            Self::Remove(held) => {
                let found = supplier.recorded(held).await?;
                let standing = found.as_ref().map_or(Standing::Settled, T::removal);
                (found, standing)
            }
        })
    }

    async fn submit(&self, supplier: &dyn Supplier<T>, request: Uuid, receipt: &Receipt) -> Result<Submission, ProviderError> {
        match self {
            Self::Create(input) => supplier.create(input.clone(), request).await,
            Self::Adopt { id, lost } => {
                let held = receipt.target(Some(request)).ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent))?;
                supplier.adopt(&held, *lost).await
            }
            Self::Release(held) => supplier.release(held).await,
            Self::Update { held, change, .. } => supplier.change(held, change, request).await,
            Self::Remove(held) => supplier.remove(held, request).await,
        }
    }
}

// --- [RECONCILIATION]

enum SubmissionState {
    DoNotReplay,
    Unsent,
    Unanswered,
    Polling(Operation),
    Accepted,
    Observed,
    Failed(String),
}

enum Decision {
    Done,
    Wait,
    Send,
    Fail(String),
    Unresolved,
}

struct Reconciliation<T> {
    receipt: Receipt,
    state: SubmissionState,
    last_contact: Option<Instant>,
    before_submission: Option<Observation<T>>,
    observation: Option<Observation<T>>,
    polling: PollingBackoff,
}

impl<T: Native> Reconciliation<T> {
    fn resume(recorded: Option<Receipt>, call: usize, now: Instant, wall: Timestamp) -> Self {
        let (state, receipt) = match recorded.filter(|receipt| receipt.call >= call) {
            Some(receipt) if receipt.call > call => (SubmissionState::DoNotReplay, Receipt { call, object: receipt.object, .. }),
            Some(receipt) if receipt.sent.is_none() => (SubmissionState::Unsent, receipt),
            Some(receipt) =>
                (receipt.submission.as_ref().map_or(SubmissionState::Unanswered, |submission| submission.operation.clone().map_or(SubmissionState::Accepted, SubmissionState::Polling)), receipt),
            None => (SubmissionState::Unsent, Receipt { call, .. }),
        };
        let last_contact = receipt.sent.and_then(|sent| now.checked_sub(Duration::try_from(wall.duration_since(sent)).unwrap_or_default()));
        Self { receipt, state, last_contact, before_submission: None, observation: None, polling: PollingBackoff::default() }
    }

    fn recently_contacted(&self, now: Instant) -> bool { self.last_contact.is_some_and(|last_contact| now.duration_since(last_contact) < Duration::from_mins(5)) }

    fn observation_is_unchanged(&self) -> bool {
        self.before_submission
            .as_ref()
            .zip(self.observation.as_ref())
            .is_some_and(|(before, current)| (&before.observed, &before.owner, before.ready, &before.failure) == (&current.observed, &current.owner, current.ready, &current.failure))
    }

    fn observe(&mut self, found: Option<Observation<T>>, is_creation: bool, now: Instant) {
        if is_creation && found.is_some() {
            self.last_contact = Some(now);
            if let SubmissionState::Unsent | SubmissionState::Unanswered | SubmissionState::Accepted = self.state {
                self.state = SubmissionState::Observed;
            }
        }
        self.observation = found;
    }

    fn decide(&self, standing: Standing, replay: Option<Replay>, now: Instant, wall: Timestamp) -> Decision {
        match (&self.state, replay, standing) {
            (SubmissionState::Failed(reason), ..) if replay.is_some() || standing != Standing::Settled => Decision::Fail(reason.clone()),
            (_, _, Standing::Settled) => Decision::Done,
            (SubmissionState::DoNotReplay, ..) if replay.is_none() => Decision::Done,
            (SubmissionState::Polling(_), ..) | (_, None, Standing::Underway) | (SubmissionState::Accepted, None, Standing::Refused(_)) => Decision::Wait,
            (_, Some(_), _) if let Some(observation) = &self.observation => observation.failure.clone().map_or(Decision::Wait, Decision::Fail),
            (SubmissionState::Accepted, None, Standing::Differs) if self.observation_is_unchanged() || self.before_submission.is_none() && self.recently_contacted(now) => Decision::Wait,
            (SubmissionState::Unanswered, None, Standing::Refused(_)) if self.recently_contacted(now) => Decision::Wait,
            (SubmissionState::Unanswered, Some(replay), _) if self.receipt.repeats(replay, wall) => Decision::Send,
            (SubmissionState::Unsent, ..) | (_, None, _) => Decision::Send,
            (_, Some(_), _) if self.recently_contacted(now) => Decision::Wait,
            (SubmissionState::Observed, ..) => Decision::Fail("the supplier no longer reports the object".to_owned()),
            (_, Some(_), _) => Decision::Unresolved,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> From<ProviderError> for Failure<Address, ProviderError> {
    fn from(error: ProviderError) -> Self { Self::Effect(error) }
}

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    pub fn supplier_call(&self) -> Result<Option<usize>, ChangeError<Address>> { Ok(self.receipt::<Receipt>()?.map(|receipt| receipt.call)) }

    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Create(request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, id: &str, lost: Option<Uuid>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Adopt { id, lost }).await
    }

    pub async fn release<T: Native>(&mut self, supplier: &dyn Supplier<T>, held: &Recorded) -> Result<(), Failure<Address, ProviderError>> {
        self.reconcile(supplier, Mutation::Release(held)).await.map(drop)
    }

    pub async fn change<'input, T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        held: &'input Recorded,
        change: T::Change<'input>,
        forced: Option<T::Change<'input>>,
    ) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Update { held, change, forced }).await
    }

    pub async fn remove<T: Native>(&mut self, supplier: &dyn Supplier<T>, held: &Recorded) -> Result<(), Failure<Address, ProviderError>> {
        self.reconcile(supplier, Mutation::Remove(held)).await.map(drop)
    }

    pub async fn abandoned<T: Native>(&mut self, supplier: &dyn Supplier<T>) -> Result<Vec<(Uuid, Observation<T>)>, Failure<Address, ProviderError>> {
        let observations = self.record.standing.iter().chain(&self.record.left).map(async |earlier| {
            let Some(Receipt { object: Some(object), failure, .. }) = earlier.rejected().map_err(|fault| self.refused(fault))? else { return Ok::<_, Failure<Address, ProviderError>>(None) };
            let found = match supplier.recorded(&object).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            };
            Ok(found.map(|found| (earlier.id, Observation { failure: found.failure.or(failure), ..found })))
        });
        let reading = stream::iter(observations).buffered(CONCURRENT_READS).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>();
        let found = self.bounded(reading).await??;
        let remaining = found.iter().map(|(id, _)| *id).collect::<BTreeSet<_>>();
        self.record.left.retain(|request| remaining.contains(&request.id));
        Ok(found)
    }

    async fn require_observation<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: Mutation<'_, T>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.reconcile(supplier, mutation).await?.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    async fn reconcile<T: Native>(&mut self, supplier: &dyn Supplier<T>, mut mutation: Mutation<'_, T>) -> Result<Option<Observation<T>>, Failure<Address, ProviderError>> {
        (self.request.outcome.is_none() || matches!(mutation, Mutation::Update { .. })).ok_or_else(|| self.refused(Fault::Stale))?;
        let (begun, replay) = (Instant::now(), matches!(mutation, Mutation::Create(_)).then(|| supplier.replay()));
        let halfway = self.deadline.map(|end| begun + end.saturating_duration_since(begun) / 2);
        let call = self.calls.next.take().ok_or_else(|| self.unfinished(Pending::Unobserved))?;
        let mut attempt = Reconciliation::resume(self.receipt()?, call, begun, Timestamp::now());
        let recorded = &attempt.receipt;
        let resumed = recorded.sent.is_some() || matches!(attempt.state, SubmissionState::DoNotReplay);
        (!matches!(mutation, Mutation::Adopt { .. }) || !resumed || recorded.target.is_some() || recorded.object.is_some())
            .ok_or_else(|| self.refused(Fault::Unresolved("the sent adoption has no recorded native identity".to_owned())))?;
        if recorded.forced {
            match &mut mutation {
                Mutation::Update { change, forced, .. } => *change = forced.take().ok_or_else(|| self.refused(Fault::Stale))?,
                _ => return Err(self.refused(Fault::Stale).into()),
            }
        }
        self.bounded(supplier.verify_scope(&format!("the order {}", self.request.id), recorded.account.as_deref(), recorded.scope.as_ref())).await??;
        loop {
            let now = Instant::now();
            let force_at = halfway.filter(|_| matches!(mutation, Mutation::Update { forced: Some(_), .. }));
            let is_late = force_at.is_some_and(|at| at <= now);
            let delay = |wait: Duration| force_at.filter(|_| !is_late).map_or(wait, |at| wait.min(at.saturating_duration_since(Instant::now())));
            if let SubmissionState::Polling(operation) = &attempt.state {
                let progress = self.bounded(supplier.status(operation)).await??;
                attempt.last_contact = Some(now);
                match progress {
                    Progress::Pending { after } if !is_late => {
                        self.pause(delay(attempt.polling.after(after))).await?;
                        continue;
                    }
                    Progress::Pending { .. } => (),
                    Progress::Awaiting(step) => return Err(self.unfinished(Pending::Awaiting(step)).into()),
                    Progress::Failed { reason } => attempt.state = SubmissionState::Failed(reason),
                    Progress::Finished => attempt.state = SubmissionState::Accepted,
                    Progress::Ending { .. } => attempt.state = SubmissionState::DoNotReplay,
                    Progress::Expired if attempt.receipt.submission.as_ref().is_some_and(|sent| sent.id.is_some()) => attempt.state = SubmissionState::Accepted,
                    Progress::Expired => attempt.state = SubmissionState::Unanswered,
                }
            }
            let (observation, standing) = match self.bounded(mutation.observe(supplier, self.request.id, &attempt.receipt)).await? {
                Err(error) if matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced)) && self.request.receipt.is_some() && !attempt.recently_contacted(now) => {
                    self.reject(attempt.receipt, Report::new(&error).to_string(), None).await?;
                    return Err(error.into());
                }
                outcome => outcome?,
            };
            let matches = observation.as_ref().is_none_or(|found| found.in_scope(supplier.provider(), attempt.receipt.account.as_deref(), attempt.receipt.scope.as_ref()));
            matches.ok_or_else(|| self.refused(Fault::Stale))?;
            attempt.observe(observation, replay.is_some(), now);
            match attempt.decide(standing, replay, now, Timestamp::now()) {
                Decision::Done => {
                    match (&mutation, &attempt.observation) {
                        (Mutation::Create(_), Some(found)) => self.calls.acquired = Some((Acquisition::Created, attempt.receipt.acquired(supplier, self.request.id, found))),
                        (Mutation::Adopt { .. }, Some(found)) => {
                            let held = self.bounded(supplier.record(found, Some(self.request.id))).await??;
                            self.calls.acquired = Some((Acquisition::Adopted, held));
                        }
                        (Mutation::Remove(held), _) => self.record.left.retain(|request| Some(request.id) != held.owner),
                        _ => (),
                    }
                    self.calls.next = Some(call + 1);
                    return Ok(attempt.observation);
                }
                Decision::Wait =>
                    if !(is_late && self.submit_forced_change(supplier, &mut mutation, &mut attempt).await?) {
                        self.pause(delay(attempt.polling.after(None))).await?;
                    },
                Decision::Send => {
                    let is_first = matches!(attempt.state, SubmissionState::Unsent);
                    if matches!(attempt.state, SubmissionState::Unanswered) {
                        self.pause(attempt.polling.after(None)).await?;
                    }
                    match self.submit_mutation(supplier, &mutation, &mut attempt).await {
                        Err(Failure::Effect(error)) if attempt.receipt.sent.is_some() && error.is_rejected() => {
                            let is_declined = error.refusal().is_some() || error.status().is_some_and(|status| matches!(status.as_u16(), 400 | 405 | 409 | 422 | 501));
                            if !(is_declined && self.submit_forced_change(supplier, &mut mutation, &mut attempt).await?) {
                                if is_first || replay.is_none() {
                                    self.reject(attempt.receipt, Report::new(&error).to_string(), None).await?;
                                }
                                return Err(Failure::Effect(error));
                            }
                        }
                        sent => sent?,
                    }
                }
                Decision::Fail(reason) =>
                    if !self.submit_forced_change(supplier, &mut mutation, &mut attempt).await? {
                        let left = replay.and(attempt.observation.as_ref()).map(|found| attempt.receipt.acquired(supplier, self.request.id, found));
                        self.reject(attempt.receipt, reason.clone(), left).await?;
                        return Err(self.refused(Fault::Rejected(reason)).into());
                    },
                Decision::Unresolved => return Err(self.refused(Fault::Unresolved("the supplier reports no object for the request".to_owned())).into()),
            }
        }
    }

    async fn submit_mutation<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: &Mutation<'_, T>, attempt: &mut Reconciliation<T>) -> Result<(), Failure<Address, ProviderError>> {
        self.remaining()?;
        if matches!(attempt.state, SubmissionState::Unsent) {
            if let (0, Some(reviewed), Some(observation)) = (attempt.receipt.call, &self.change.observed, &attempt.observation) {
                let live = serde_json::to_value(&observation.observed).map_err(|source| self.refused(Fault::unusable("observation", source)))?;
                matches_reviewed_fields(reviewed, &live).ok_or_else(|| self.refused(Fault::Stale))?;
            }
            attempt.receipt.account = match attempt.observation.as_ref().and_then(|found| found.observed.native_account()) {
                Some(account) => Some(account.to_owned()),
                None => self.bounded(supplier.account()).await??,
            };
            attempt.receipt.sent = Some(Timestamp::now());
            attempt.receipt.scope = Some(supplier.native_scope(attempt.observation.as_ref().map(|found| &found.location)));
            attempt.receipt.target = attempt.observation.as_ref().filter(|_| matches!(mutation, Mutation::Adopt { .. })).map(|found| found.identity.clone());
        }
        self.remaining()?;
        attempt.receipt.object = self.calls.acquired.as_ref().map(|(_, held)| held.clone());
        let pending = self.request.outcome.is_none();
        if pending {
            let previous = self.record.latest.take();
            self.submit(&attempt.receipt).await?;
            if let Err(stopped) = self.remaining() {
                self.record.latest = previous;
                self.request.receipt = self.record.open().and_then(|request| request.receipt.clone());
                self.save().await?;
                return Err(stopped.into());
            }
        }
        if matches!((&attempt.state, mutation), (SubmissionState::Unanswered, Mutation::Create(_))) && !attempt.receipt.repeats(supplier.replay(), Timestamp::now()) {
            return Err(self.refused(Fault::Unresolved("the order's replay period ended".to_owned())).into());
        }
        let submission = self.before_deadline(mutation.submit(supplier, self.request.id, &attempt.receipt)).await??;
        if !matches!(attempt.state, SubmissionState::Unanswered) {
            attempt.polling = PollingBackoff::default();
        }
        attempt.state = submission.operation.clone().map_or(SubmissionState::Accepted, SubmissionState::Polling);
        attempt.receipt.submission = Some(submission);
        (attempt.last_contact, attempt.before_submission) = (Some(Instant::now()), attempt.observation.take());
        if pending {
            self.submit(&attempt.receipt).await?;
        }
        self.submitted(attempt.receipt.submission.as_ref().and_then(|accepted| accepted.id.as_deref()));
        Ok(())
    }

    async fn submit_forced_change<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: &mut Mutation<'_, T>, attempt: &mut Reconciliation<T>) -> Result<bool, Failure<Address, ProviderError>> {
        let Mutation::Update { held, forced, .. } = mutation else { return Ok(false) };
        let Some(change) = forced.take() else { return Ok(false) };
        let forced_mutation = Mutation::Update { held, change, forced: None };
        let replacement = Receipt { sent: attempt.receipt.sent.map(|_| Timestamp::now()), submission: None, forced: true, ..attempt.receipt.clone() };
        let original = core::mem::replace(&mut attempt.receipt, replacement);
        match self.submit_mutation(supplier, &forced_mutation, attempt).await {
            Err(Failure::Effect(error)) if attempt.receipt.sent.is_some() && error.is_rejected() => {
                attempt.receipt = original;
                if self.request.outcome.is_none() {
                    self.submit(&attempt.receipt).await?;
                }
                Ok(false)
            }
            sent => sent.map(|()| {
                *mutation = forced_mutation;
                true
            }),
        }
    }

    async fn reject(&mut self, receipt: Receipt, reason: String, left: Option<Recorded>) -> Result<(), Failure<Address, ProviderError>> {
        if self.request.outcome.is_some() {
            return Ok(());
        }
        let call = receipt.call;
        let failure = left.as_ref().map(|_| reason.clone());
        if let Some((acquired, object)) = self.calls.acquired.take().or_else(|| left.map(|object| (Acquisition::Created, object))) {
            self.request.submit(&Receipt { object: Some(object), failure, ..receipt }).map_err(|fault| self.refused(fault))?;
            self.request.settle(Err(reason));
            self.record.latest = None;
            if matches!(acquired, Acquisition::Created) && self.record.standing.is_some() {
                self.record.left.push(self.request.clone());
            } else {
                self.record.standing = Some(self.request.clone());
            }
            self.save().await?;
        } else {
            self.settle(Err(reason)).await?;
        }
        self.calls.next = Some(call + 1);
        Ok(())
    }
}

fn matches_reviewed_fields(reviewed: &Value, live: &Value) -> bool {
    match (reviewed, live) {
        (Value::Object(reviewed), Value::Object(live)) => reviewed.iter().all(|(name, reviewed)| live.get(name).is_some_and(|live| matches_reviewed_fields(reviewed, live))),
        _ => reviewed == live,
    }
}

impl<Address> Request<Address> {
    fn rejected(&self) -> Result<Option<Receipt>, Fault> { matches!(self.outcome, Some(Err(_))).then(|| self.receipt()).transpose().map(Option::flatten) }

    pub fn object(&self) -> Result<Option<Recorded>, Fault> { self.rejected().map(|receipt| receipt.and_then(|receipt| receipt.object)) }

    pub fn claims_supplier<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> Result<bool, Fault> {
        Ok(found.is_owned_by(self.id)
            && self.receipt::<Receipt>()?.is_some_and(|receipt| match &receipt.object {
                Some(held) => held.account.as_deref() == account && held.matches(provider, account, found),
                None =>
                    receipt.sent.is_some()
                        && receipt.account.as_deref() == account
                        && receipt.scope.as_ref().is_some_and(|scope| scope.contains(provider, &found.location))
                        && receipt.target.as_ref().is_none_or(|target| found.is(provider, target))
                        && receipt.submission.as_ref().and_then(|submitted| submitted.id.as_deref()).is_none_or(|id| is_same(provider, &found.identity.id, id)),
            }))
    }
}

impl<Address> Record<Address> {
    pub fn decide(&mut self, request: Uuid, object: Option<&str>) -> Result<(), Fault> {
        let open = self.latest.as_mut().filter(|held| held.id == request && held.outcome.is_none()).ok_or(Fault::Stale)?;
        let receipt = open.receipt::<Receipt>()?.ok_or(Fault::Stale)?;
        match object {
            Some(id) => open.submit(&Receipt { sent: Some(receipt.sent.unwrap_or(open.at)), submission: Some(Submission::new(id, None)), ..receipt }),
            None if receipt.call > 0 => open.submit(&Receipt { sent: None, submission: None, ..receipt }),
            None => {
                open.settle(Err("an operator found that it created nothing".to_owned()));
                Ok(())
            }
        }
    }
}
