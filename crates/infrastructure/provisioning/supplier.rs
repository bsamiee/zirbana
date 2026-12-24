use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::error::Report;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Observation, Operation, Progress, ProviderError, Recorded, Refusal, Replay, Resource, Standing, Submission, Supplier};

use crate::execution::{ChangeError, Failure, Fault, Step};
use crate::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub call: usize,
    pub sent: Timestamp,
    pub submission: Option<Submission>,
}

#[derive(Debug, Default)]
pub(crate) struct Calls {
    made: usize,
    has_created: bool,
}

pub trait Goal {
    type Observed: PartialEq + Serialize;
    type Error: Error;

    fn replay(&self) -> Option<Replay>;

    fn rejected(error: &Self::Error) -> bool;

    fn read(&self, request: Uuid, accepted: Option<&Submission>) -> impl Future<Output = Result<(Option<Observation<Self::Observed>>, Standing), Self::Error>>;

    fn submit(&self, request: Uuid, found: Option<&Observation<Self::Observed>>) -> impl Future<Output = Result<Submission, Self::Error>>;

    fn status(&self, operation: &Operation) -> impl Future<Output = Result<Progress, Self::Error>>;

    fn insist(&mut self) -> bool { false }
}

pub trait Native = PartialEq + Resource + Serialize where for<'input> <Self as Resource>::Request<'input>: Clone;

enum Wanted<'input, T: Resource> {
    Created(T::Request<'input>),
    Adopted(&'input Identity),
    Changed { held: &'input Recorded, change: T::Change<'input>, forced: Option<T::Change<'input>>, insists: bool },
    Removed(&'input Recorded),
}

impl<T: Native> Goal for (&dyn Supplier<T>, Wanted<'_, T>) {
    type Error = ProviderError;
    type Observed = T;

    fn replay(&self) -> Option<Replay> { if let Wanted::Created(_) = self.1 { Some(self.0.replay()) } else { None } }

    fn rejected(error: &ProviderError) -> bool { error.rejected() }

    async fn read(&self, request: Uuid, accepted: Option<&Submission>) -> Result<(Option<Observation<T>>, Standing), ProviderError> {
        let (supplier, wanted) = self;
        Ok(match wanted {
            Wanted::Created(_) => {
                let found = supplier.read(accepted.and_then(|accepted| accepted.id.as_deref()).map_or(Lookup::Owner(request), Lookup::Id)).await?;
                let standing = found.as_ref().map_or(Standing::Differs, |found| if found.ready { Standing::Settled } else { Standing::Underway });
                (found, standing)
            }
            Wanted::Adopted(identity) => {
                let found = supplier.read(Lookup::Id(&identity.id)).await?;
                let is_owned = found.as_ref().is_some_and(|found| found.is(supplier.provider(), identity) && supplier.owns(found, Some(request)));
                (found, if is_owned { Standing::Settled } else { Standing::Differs })
            }
            Wanted::Changed { held, change, .. } => {
                let found = supplier.require(held).await?;
                let standing = T::compare(&found, change, supplier.provider());
                (Some(found), standing)
            }
            Wanted::Removed(held) => match supplier.require(held).await {
                Err(error) if error.refusal() == Some(Refusal::Absent) => (None, Standing::Settled),
                found => {
                    let found = found?;
                    let standing = T::removal(&found);
                    (Some(found), standing)
                }
            },
        })
    }

    async fn submit(&self, request: Uuid, _: Option<&Observation<T>>) -> Result<Submission, ProviderError> {
        let (supplier, wanted) = self;
        match wanted {
            Wanted::Created(input) => supplier.create(input.clone(), request).await,
            Wanted::Adopted(identity) => supplier.adopt(&Recorded { identity: (*identity).clone(), owner: Some(request) }).await,
            Wanted::Changed { held, change, insists, .. } => match supplier.change(held, change, request).await {
                Err(error) if *insists && matches!(error.refusal(), Some(Refusal::Unsupported(_))) => Ok(Submission::new(&held.identity.id, None)),
                submitted => submitted,
            },
            Wanted::Removed(held) => supplier.remove(held, request).await,
        }
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    fn insist(&mut self) -> bool {
        let Wanted::Changed { change, forced, insists, .. } = &mut self.1 else { return false };
        let is_stronger = forced.take().map(|stronger| *change = stronger).is_some();
        *insists |= is_stronger;
        is_stronger
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Ord> Step<'_, Address> {
    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Created(request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, identity: &Identity) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Adopted(identity)).await
    }

    pub async fn change<'input, T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        held: &'input Recorded,
        change: T::Change<'input>,
        forced: Option<T::Change<'input>>,
    ) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Changed { held, change, forced, insists: false }).await
    }

    pub async fn remove<T: Native>(&mut self, supplier: &dyn Supplier<T>, held: &Recorded) -> Result<(), Failure<Address, ProviderError>> {
        self.converge((supplier, Wanted::Removed(held))).await.map(drop)
    }

    async fn found<T: Native>(&mut self, supplier: &dyn Supplier<T>, wanted: Wanted<'_, T>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.converge((supplier, wanted)).await?.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    pub async fn converge<G: Goal>(&mut self, mut goal: G) -> Result<Option<Observation<G::Observed>>, Failure<Address, G::Error>> {
        let (id, call, replay) = (self.request.id, self.calls.made, goal.replay());
        self.calls.made += 1;
        let recorded = self.request.receipt.as_ref().map(serde_path_to_error::deserialize::<_, Receipt>).transpose().map_err(|source| self.refused(Fault::unusable("receipt", source)))?;
        let is_passed = recorded.as_ref().is_some_and(|receipt| receipt.call > call);
        let mut receipt = recorded.filter(|receipt| receipt.call == call);
        let mut following = receipt.as_ref().and_then(|receipt| receipt.submission.as_ref()?.operation.clone());
        let (mut acted, mut failure, mut is_expired, mut delays) = (None, None, false, delays());
        let mut halfway = self.deadline.map(|end| Instant::now() + end.saturating_duration_since(Instant::now()) / 2);
        loop {
            if halfway.take_if(|at| Instant::now() >= *at).is_some() && goal.insist() {
                (following, acted) = (None, None);
            }
            if let Some(operation) = following.take() {
                match goal.status(&operation).await.map_err(Failure::Effect)? {
                    Progress::Pending { after } => {
                        self.idle(sleep(after.or_else(|| delays.next()).unwrap_or_default())).await?;
                        following = Some(operation);
                        continue;
                    }
                    Progress::Awaiting(step) => return Err(self.refused(Fault::Unfinished(step)).into()),
                    Progress::Failed { reason } => failure = Some(reason),
                    Progress::Expired => is_expired = true,
                    Progress::Finished => (),
                }
            }
            let accepted = receipt.as_ref().and_then(|receipt| receipt.submission.as_ref());
            let (found, standing) = goal.read(id, accepted).await.map_err(Failure::Effect)?;
            if is_passed || standing == Standing::Settled {
                self.calls.has_created |= replay.is_some();
                return Ok(found);
            }
            let is_left = replay.is_some() && accepted.is_some() && found.is_some();
            if let Some(reason) = failure.take().or_else(|| found.as_ref().filter(|_| is_left)?.failure.clone()) {
                self.reject(reason.clone(), is_left).await?;
                return Err(self.refused(Fault::Rejected(reason)).into());
            }
            let is_due = match (standing, replay, &receipt) {
                (Standing::Settled | Standing::Underway, ..) => false,
                (Standing::Refused(_), ..) => accepted.is_none(),
                (Standing::Differs, None, _) => acted.as_ref() != Some(&found),
                (Standing::Differs, Some(_), None) => true,
                (Standing::Differs, Some(_), Some(_)) if accepted.is_some() && !is_expired => false,
                (Standing::Differs, Some(replay), Some(Receipt { sent, .. })) => {
                    let elapsed = Duration::try_from(Timestamp::now().duration_since(*sent)).unwrap_or(Duration::MAX);
                    let lost = if is_expired { "the supplier no longer reports the operation it accepted" } else { "the supplier gave no answer" };
                    replay.repeats(elapsed).ok_or_else(|| self.refused(Fault::Unresolved(lost.to_owned())))?;
                    true
                }
            };
            if !is_due {
                self.idle(sleep(delays.next().unwrap_or_default())).await?;
                continue;
            }
            self.idle(ready(())).await?;
            let is_first = receipt.is_none();
            if is_first && call == 0 && self.differs(found.as_ref())? {
                let stale = self.refused(Fault::Stale);
                self.reject(stale.fault.to_string(), false).await?;
                return Err(stale.into());
            }
            let sent = receipt.as_ref().map_or_else(Timestamp::now, |receipt| receipt.sent);
            self.record(Receipt { call, sent, submission: None }).await?;
            match goal.submit(id, found.as_ref()).await {
                Ok(submission) => {
                    self.submitted(submission.id.as_deref());
                    following.clone_from(&submission.operation);
                    receipt = Some(self.record(Receipt { call, sent, submission: Some(submission) }).await?);
                    (acted, is_expired, delays) = (Some(found), false, self::delays());
                }
                Err(error) => {
                    if G::rejected(&error) && (is_first || replay.is_none()) {
                        self.reject(Report::new(&error).to_string(), false).await?;
                    }
                    return Err(Failure::Effect(error));
                }
            }
        }
    }

    fn differs(&self, found: Option<&Observation<impl Serialize>>) -> Result<bool, ChangeError<Address>> {
        let live = serde_json::to_value(found.map(|found| &found.observed)).map_err(|source| self.refused(Fault::unusable("observation", source)))?;
        Ok(self.change.observed.as_ref().is_some_and(|reviewed| *reviewed != live))
    }

    async fn reject(&mut self, reason: String, is_left: bool) -> Result<(), ChangeError<Address>> {
        let is_open = self.calls.has_created || is_left && self.standing.is_some();
        if is_open { Ok(()) } else { self.settle(Err(reason), is_left).await }
    }

    async fn record(&mut self, receipt: Receipt) -> Result<Receipt, ChangeError<Address>> {
        let recorded = serde_json::to_value(&receipt).map_err(|source| self.refused(Fault::unusable("receipt", source)))?;
        self.request.receipt = Some(recorded);
        self.proceed().await.map(|()| receipt)
    }
}

impl<Address> Record<Address> {
    pub fn decide(&mut self, request: Uuid, object: Option<&str>) -> Result<(), Fault> {
        let open = self.latest.as_mut().filter(|held| held.id == request && held.outcome.is_none()).ok_or(Fault::Stale)?;
        match object {
            Some(object) => {
                let sent = open.receipt.as_ref().map(serde_path_to_error::deserialize::<_, Receipt>).transpose().map_err(|source| Fault::unusable("receipt", source))?;
                let (call, sent) = sent.map_or((0, open.at), |receipt| (receipt.call, receipt.sent));
                let named = Receipt { call, sent, submission: Some(Submission::new(object, None)) };
                open.receipt = Some(serde_json::to_value(named).map_err(|source| Fault::unusable("receipt", source))?);
            }
            None => open.outcome = Some(Err("an operator found that it created nothing".to_owned())),
        }
        Ok(())
    }
}

fn delays() -> ExponentialBackoff { ExponentialBuilder::default().with_jitter().without_max_times().build() }
