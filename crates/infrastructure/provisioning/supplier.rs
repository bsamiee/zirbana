use core::time::Duration;
use std::error::Report;

use futures::future::join_all;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Observation, Operation, PollingBackoff, Progress, ProviderError, Recorded, Refusal, Replay, Resource, Standing, Submission, Supplier};

use crate::execution::{Failure, Fault, Pending, Step};
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Native = PartialEq + Resource + Serialize where for<'input> <Self as Resource>::Request<'input>: Clone;

// --- [REQUESTS]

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
    index: usize,
    acquired: Option<(Acquisition, Identity)>,
}

#[derive(Debug, Clone, Copy)]
enum Acquisition {
    Adopted,
    Created,
}

// --- [MUTATIONS]

enum Mutation<'input, T: Resource> {
    Create(T::Request<'input>),
    Adopt { identity: &'input Identity, lost: Option<Uuid> },
    Release(&'input Recorded),
    Update { held: &'input Recorded, change: T::Change<'input>, forced: Option<T::Change<'input>> },
    Remove(&'input Recorded),
}

impl<T: Native> Mutation<'_, T> {
    async fn observe(&self, supplier: &dyn Supplier<T>, request: Uuid, submitted_id: Option<&str>) -> Result<(Option<Observation<T>>, Standing), ProviderError> {
        Ok(match self {
            Self::Create(input) => {
                let found = match submitted_id {
                    Some(id) => match supplier.read(Lookup::Id(id)).await? {
                        Some(found) if found.owner.is_some() && !supplier.owns(&found, Some(request)) => return Err(supplier.provider().refuse(id, Refusal::Foreign)),
                        found => found,
                    },
                    None => supplier.made(input, request).await?,
                };
                let standing = found.as_ref().map_or(Standing::Differs, |found| if found.ready { Standing::Settled } else { Standing::Underway });
                (found, standing)
            }
            Self::Adopt { identity, .. } => {
                let found = supplier.read(Lookup::Id(&identity.id)).await?;
                let is_owned = found.as_ref().is_some_and(|found| found.is(supplier.provider(), identity) && supplier.owns(found, Some(request)));
                (found, if is_owned { Standing::Settled } else { Standing::Differs })
            }
            Self::Release(held) => {
                let found = supplier.read(Lookup::Id(&held.identity.id)).await?;
                let is_marked = found.as_ref().is_some_and(|found| supplier.is_marked(found, held));
                (found, if is_marked { Standing::Differs } else { Standing::Settled })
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

    async fn submit(&self, supplier: &dyn Supplier<T>, request: Uuid) -> Result<Submission, ProviderError> {
        match self {
            Self::Create(input) => supplier.create(input.clone(), request).await,
            Self::Adopt { identity, lost } => supplier.adopt(&Recorded { identity: (*identity).clone(), owner: Some(request), account: None }, *lost).await,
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
        let completed_earlier = recorded.as_ref().is_some_and(|receipt| receipt.call > call);
        let (state, receipt) = match recorded.filter(|receipt| receipt.call == call) {
            Some(receipt) =>
                (receipt.submission.as_ref().map_or(SubmissionState::Unanswered, |submission| submission.operation.clone().map_or(SubmissionState::Accepted, SubmissionState::Polling)), receipt),
            None => (if completed_earlier { SubmissionState::DoNotReplay } else { SubmissionState::Unsent }, Receipt { call, sent: wall, .. }),
        };
        let last_contact = now.checked_sub(Duration::try_from(wall.duration_since(receipt.sent)).unwrap_or_default());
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
        let age = || Duration::try_from(wall.duration_since(self.receipt.sent)).unwrap_or(Duration::MAX);
        match (&self.state, replay, standing) {
            (SubmissionState::Failed(reason), ..) if replay.is_some() || standing != Standing::Settled => Decision::Fail(reason.clone()),
            (_, _, Standing::Settled) => Decision::Done,
            (SubmissionState::DoNotReplay, ..) if replay.is_none() || self.observation.is_some() => Decision::Done,
            (SubmissionState::Polling(_), ..) | (_, None, Standing::Underway) | (SubmissionState::Accepted, None, Standing::Refused(_)) => Decision::Wait,
            (_, Some(_), _) if let Some(observation) = &self.observation => observation.failure.clone().map_or(Decision::Wait, Decision::Fail),
            (SubmissionState::Accepted, None, Standing::Differs) if self.observation_is_unchanged() => Decision::Wait,
            (SubmissionState::Unanswered, None, Standing::Refused(_)) if self.recently_contacted(now) => Decision::Wait,
            (SubmissionState::Unanswered, Some(replay), _) if replay.repeats(age()) => Decision::Send,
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
    #[must_use]
    pub fn reached(&self) -> usize { self.request.receipt::<Receipt>().ok().flatten().map_or(0, |receipt| receipt.call) }

    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Create(request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, identity: &Identity, lost: Option<Uuid>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Adopt { identity, lost }).await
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
            let Some(Receipt { object: Some(object), failure, .. }) = earlier.rejected().map_err(|fault| self.refused(fault))? else { return Ok(None) };
            let found = match supplier.recorded(&object).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            };
            Ok(found.map(|found| (earlier.id, Observation { failure: found.failure.or(failure), ..found })))
        });
        let found = join_all(observations).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, Failure<Address, ProviderError>>>()?;
        self.record.left.retain(|request| found.iter().any(|(id, _)| *id == request.id));
        Ok(found)
    }

    async fn require_observation<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: Mutation<'_, T>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.reconcile(supplier, mutation).await?.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    async fn reconcile<T: Native>(&mut self, supplier: &dyn Supplier<T>, mut mutation: Mutation<'_, T>) -> Result<Option<Observation<T>>, Failure<Address, ProviderError>> {
        let (begun, replay) = (Instant::now(), matches!(mutation, Mutation::Create(_)).then(|| supplier.replay()));
        let halfway = self.deadline.map(|end| begun + end.saturating_duration_since(begun) / 2);
        let mut attempt = Reconciliation::resume(self.receipt()?, self.calls.index, begun, Timestamp::now());
        self.calls.index += 1;
        loop {
            let now = Instant::now();
            let is_late = halfway.is_some_and(|halfway| halfway <= now) && matches!(mutation, Mutation::Update { forced: Some(_), .. });
            if let SubmissionState::Polling(operation) = &attempt.state {
                let progress = supplier.status(operation).await?;
                attempt.last_contact = Some(now);
                match progress {
                    Progress::Pending { after } if !is_late => {
                        self.pause(attempt.polling.after(after)).await?;
                        continue;
                    }
                    Progress::Pending { .. } => (),
                    Progress::Awaiting(step) => return Err(self.unfinished(Pending::Awaiting(step)).into()),
                    Progress::Failed { reason } => attempt.state = SubmissionState::Failed(reason),
                    Progress::Finished => attempt.state = SubmissionState::Accepted,
                    Progress::Ending { .. } => attempt.state = SubmissionState::DoNotReplay,
                    Progress::Expired => attempt.state = SubmissionState::Unanswered,
                }
            }
            let submitted_id = attempt.receipt.submission.as_ref().and_then(|submission| submission.id.as_deref());
            let (observation, standing) = match mutation.observe(supplier, self.request.id, submitted_id).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced)) && !attempt.recently_contacted(now) => {
                    self.reject(supplier, Report::new(&error).to_string(), None).await?;
                    return Err(error.into());
                }
                outcome => outcome?,
            };
            attempt.observe(observation, replay.is_some(), now);
            match attempt.decide(standing, replay, now, Timestamp::now()) {
                Decision::Done => {
                    match (&mutation, &attempt.observation) {
                        (Mutation::Create(_), Some(found)) => self.calls.acquired = Some((Acquisition::Created, found.identity.clone())),
                        (Mutation::Adopt { .. }, Some(found)) if supplier.marks() => self.calls.acquired = Some((Acquisition::Adopted, found.identity.clone())),
                        (Mutation::Remove(held), _) => self.record.left.retain(|request| Some(request.id) != held.owner),
                        _ => (),
                    }
                    return Ok(attempt.observation);
                }
                Decision::Wait =>
                    if !(is_late && self.submit_forced_change(supplier, &mut mutation, &mut attempt).await?) {
                        self.pause(attempt.polling.after(None)).await?;
                    },
                Decision::Send => {
                    let is_first = matches!(attempt.state, SubmissionState::Unsent);
                    if matches!(attempt.state, SubmissionState::Unanswered) {
                        self.pause(attempt.polling.after(None)).await?;
                    }
                    match self.submit_mutation(supplier, &mutation, &mut attempt).await {
                        Err(Failure::Effect(error)) if error.is_rejected() => {
                            let is_declined = error.refusal().is_some() || error.status().is_some_and(|status| matches!(status.as_u16(), 400 | 405 | 409 | 422 | 501));
                            if !(is_declined && self.submit_forced_change(supplier, &mut mutation, &mut attempt).await?) {
                                if is_first || replay.is_none() {
                                    self.reject(supplier, Report::new(&error).to_string(), None).await?;
                                }
                                return Err(Failure::Effect(error));
                            }
                        }
                        sent => sent?,
                    }
                }
                Decision::Fail(reason) =>
                    if !self.submit_forced_change(supplier, &mut mutation, &mut attempt).await? {
                        self.reject(supplier, reason.clone(), replay.and(attempt.observation).map(|failed| failed.identity)).await?;
                        return Err(self.refused(Fault::Rejected(reason)).into());
                    },
                Decision::Unresolved => return Err(self.refused(Fault::Unresolved("the supplier reports no object for the request".to_owned())).into()),
            }
        }
    }

    async fn submit_mutation<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: &Mutation<'_, T>, attempt: &mut Reconciliation<T>) -> Result<(), Failure<Address, ProviderError>> {
        self.remaining()?;
        match attempt.state {
            SubmissionState::Unsent => {
                if let (0, Some(reviewed), Some(observation)) = (attempt.receipt.call, &self.change.observed, &attempt.observation) {
                    let live = serde_json::to_value(&observation.observed).map_err(|source| self.refused(Fault::unusable("observation", source)))?;
                    matches_reviewed_fields(reviewed, &live).ok_or_else(|| self.refused(Fault::Stale))?;
                }
                attempt.receipt.sent = Timestamp::now();
                if matches!(mutation, Mutation::Create(_)) {
                    attempt.receipt.account = supplier.account().await?;
                }
            }
            SubmissionState::Unanswered => supplier.verify_account(&format!("the order {}", self.request.id), attempt.receipt.account.as_deref()).await?,
            _ => (),
        }
        self.submit(&attempt.receipt).await?;
        let submission = mutation.submit(supplier, self.request.id).await?;
        self.submitted(submission.id.as_deref());
        if !matches!(attempt.state, SubmissionState::Unanswered) {
            attempt.polling = PollingBackoff::default();
        }
        attempt.state = submission.operation.clone().map_or(SubmissionState::Accepted, SubmissionState::Polling);
        attempt.receipt.submission = Some(submission);
        (attempt.last_contact, attempt.before_submission) = (Some(Instant::now()), attempt.observation.take());
        self.submit(&attempt.receipt).await.map_err(Into::into)
    }

    async fn submit_forced_change<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: &mut Mutation<'_, T>, attempt: &mut Reconciliation<T>) -> Result<bool, Failure<Address, ProviderError>> {
        let Mutation::Update { held, forced, .. } = mutation else { return Ok(false) };
        let Some(change) = forced.take() else { return Ok(false) };
        let forced_mutation = Mutation::Update { held, change, forced: None };
        match self.submit_mutation(supplier, &forced_mutation, attempt).await {
            Err(Failure::Effect(error)) if error.refusal().is_some() => Ok(false),
            sent => sent.map(|()| {
                *mutation = forced_mutation;
                true
            }),
        }
    }

    async fn reject<T: Native>(&mut self, supplier: &dyn Supplier<T>, reason: String, left: Option<Identity>) -> Result<(), Failure<Address, ProviderError>> {
        let failure = left.as_ref().map(|_| reason.clone());
        let Some((acquired, identity)) = self.calls.acquired.clone().or_else(|| left.map(|identity| (Acquisition::Created, identity))) else {
            return self.settle(Err(reason)).await.map_err(Into::into);
        };
        let object = supplier.record(identity, Some(self.request.id)).await?;
        if let Some(receipt) = self.receipt::<Receipt>()? {
            self.request.submit(&Receipt { object: Some(object), failure, ..receipt }).map_err(|fault| self.refused(fault))?;
        }
        self.request.settle(Err(reason));
        let request = self.request.clone();
        self.record.latest = None;
        if matches!(acquired, Acquisition::Created) && self.record.standing.as_ref().is_some_and(|earlier| earlier.id != request.id) {
            self.record.left.retain(|earlier| earlier.id != request.id);
            self.record.left.push(request);
        } else {
            self.record.standing = Some(request);
        }
        self.save().await.map_err(Into::into)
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
