use core::time::Duration;
use std::error::Report;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Looks, Observation, Progress, ProviderError, Recorded, Refusal, Resource, Standing, Submission, Supplier};

use crate::execution::{ChangeError, Failure, Fault, Pending, Step};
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
    taken: Option<Taken>,
}

#[derive(Debug, Clone, Copy)]
enum Taken {
    Adopted,
    Created,
}

pub trait Native = PartialEq + Resource + Serialize where for<'input> <Self as Resource>::Request<'input>: Clone;

enum Wanted<'input, T: Resource> {
    Created(T::Request<'input>),
    Adopted(&'input Identity),
    Released(&'input Recorded),
    Changed { held: &'input Recorded, change: T::Change<'input>, forced: Option<T::Change<'input>> },
    Removed(&'input Recorded),
}

impl<T: Native> Wanted<'_, T> {
    async fn read(&self, supplier: &dyn Supplier<T>, request: Uuid, accepted: Option<&Submission>) -> Result<(Option<Observation<T>>, Standing), ProviderError> {
        Ok(match self {
            Self::Created(input) => {
                let found = match accepted.and_then(|accepted| accepted.id.as_deref()) {
                    Some(id) => supplier.read(Lookup::Id(id)).await?,
                    None => supplier.made(input, request).await?,
                };
                let standing = found.as_ref().map_or(Standing::Differs, |found| if found.ready { Standing::Settled } else { Standing::Underway });
                (found, standing)
            }
            Self::Adopted(identity) => {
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
            Self::Removed(held) => match supplier.require(held).await {
                Err(error) if error.refusal() == Some(Refusal::Absent) => (None, Standing::Settled),
                found => {
                    let found = found?;
                    let standing = T::removal(&found);
                    (Some(found), standing)
                }
            },
        })
    }

    async fn submit(&self, supplier: &dyn Supplier<T>, request: Uuid) -> Result<Submission, ProviderError> {
        match self {
            Self::Created(input) => supplier.create(input.clone(), request).await,
            Self::Adopted(identity) => supplier.adopt(&Recorded { identity: (*identity).clone(), owner: Some(request) }).await,
            Self::Released(held) => supplier.release(held).await,
            Self::Changed { held, change, .. } => supplier.change(held, change, request).await,
            Self::Removed(held) => supplier.remove(held, request).await,
        }
    }

    fn taken(&self, supplier: &dyn Supplier<T>) -> Option<Taken> {
        match self {
            Self::Created(_) => Some(Taken::Created),
            Self::Adopted(_) => supplier.marks().then_some(Taken::Adopted),
            Self::Released(_) | Self::Changed { .. } | Self::Removed(_) => None,
        }
    }

    fn insist(&mut self) -> bool {
        let Self::Changed { change, forced, .. } = self else { return false };
        forced.take().map(|stronger| *change = stronger).is_some()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    #[must_use]
    pub fn reached(&self) -> usize { self.request.receipt.as_ref().and_then(|receipt| Receipt::deserialize(receipt).ok()).map_or(0, |receipt| receipt.call) }

    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Created(request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, identity: &Identity) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.found(supplier, Wanted::Adopted(identity)).await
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

    async fn found<T: Native>(&mut self, supplier: &dyn Supplier<T>, wanted: Wanted<'_, T>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.converge(supplier, wanted).await?.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    async fn converge<T: Native>(&mut self, supplier: &dyn Supplier<T>, mut wanted: Wanted<'_, T>) -> Result<Option<Observation<T>>, Failure<Address, ProviderError>> {
        let (id, call) = (self.request.id, self.calls.made);
        let replay = matches!(wanted, Wanted::Created(_)).then(|| supplier.replay());
        self.calls.made += 1;
        let recorded = self.receipt::<Receipt>()?;
        let is_passed = recorded.as_ref().is_some_and(|receipt| receipt.call > call);
        let mut receipt = recorded.filter(|receipt| receipt.call == call);
        let mut following = receipt.as_ref().and_then(|receipt| receipt.submission.as_ref()?.operation.clone());
        let (mut acted, mut failure, mut declined, mut is_expired, mut is_forced, mut looks) = (None, None, None, false, false, Looks::default());
        let mut misses = None::<u8>;
        let mut halfway = self.deadline.map(|end| Instant::now() + end.saturating_duration_since(Instant::now()) / 2);
        loop {
            if halfway.take_if(|at| Instant::now() >= *at).is_some() && wanted.insist() {
                (following, acted, is_forced) = (None, None, true);
            }
            if let Some(operation) = following.take() {
                match supplier.status(&operation).await.map_err(Failure::Effect)? {
                    Progress::Pending { after } => {
                        self.pause(looks.after(after)).await?;
                        following = Some(operation);
                        continue;
                    }
                    Progress::Awaiting(step) => return Err(self.unfinished(Pending::Awaiting(step)).into()),
                    Progress::Failed { reason } => failure = Some(reason),
                    Progress::Expired => {
                        self.pause(looks.after(None)).await?;
                        is_expired = true;
                    }
                    Progress::Finished => (),
                }
            }
            let accepted = receipt.as_ref().and_then(|receipt| receipt.submission.as_ref());
            let (found, standing) = wanted.read(supplier, id, accepted).await.map_err(Failure::Effect)?;
            if is_passed || standing == Standing::Settled {
                self.calls.taken = wanted.taken(supplier).or(self.calls.taken);
                return Ok(found);
            }
            let is_left = replay.is_some() && accepted.is_some() && found.is_some();
            if let Some(reason) = failure.take().or_else(|| found.as_ref().filter(|_| is_left)?.failure.clone()) {
                self.reject(reason.clone(), is_left).await?;
                return Err(self.refused(Fault::Rejected(reason)).into());
            }
            misses = if found.is_some() { Some(0) } else { misses.map(|misses| misses.saturating_add(1)) };
            if replay.is_some() && accepted.is_some() && misses.is_some_and(|misses| misses > 1) {
                let gone = "the supplier showed it after the order and shows it no more".to_owned();
                self.reject(gone.clone(), false).await?;
                return Err(self.refused(Fault::Rejected(gone)).into());
            }
            let is_due = match (standing, replay, &receipt) {
                (Standing::Settled | Standing::Underway, ..) => false,
                (Standing::Refused(_), ..) => accepted.is_none(),
                (Standing::Differs, None, _) => is_expired || acted.as_ref() != Some(&found),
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
                self.pause(looks.after(None)).await?;
                continue;
            }
            self.remaining()?;
            let is_first = receipt.is_none();
            if is_first && call == 0 && self.differs(found.as_ref())? {
                let stale = self.refused(Fault::Stale);
                self.reject(stale.fault.to_string(), false).await?;
                return Err(stale.into());
            }
            let sent = receipt.as_ref().map_or_else(Timestamp::now, |receipt| receipt.sent);
            self.record(Receipt { call, sent, submission: None }).await?;
            let submitted = match wanted.submit(supplier, id).await {
                Err(error) if error.rejected() && wanted.insist() => {
                    (acted, is_forced, declined) = (None, true, Some(error));
                    continue;
                }
                Err(error) if is_forced && matches!(error.refusal(), Some(Refusal::Unsupported(_))) => declined.take().map_or(Ok(Submission { id: None, operation: None }), Err),
                submitted => submitted,
            };
            match submitted {
                Ok(submission) => {
                    self.submitted(submission.id.as_deref());
                    following.clone_from(&submission.operation);
                    receipt = Some(self.record(Receipt { call, sent, submission: Some(submission) }).await?);
                    looks = if acted.as_ref() == Some(&found) { looks } else { Looks::default() };
                    (acted, is_expired) = (Some(found), false);
                }
                Err(error) => {
                    if error.rejected() && (is_first || replay.is_none()) {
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
        let taken = self.calls.taken.or_else(|| is_left.then_some(Taken::Created));
        match taken {
            Some(Taken::Created) if self.standing.is_some() => Ok(()),
            taken => self.settle(Err(reason), taken.is_some()).await,
        }
    }

    async fn record(&mut self, receipt: Receipt) -> Result<Receipt, ChangeError<Address>> { self.submit(&receipt).await.map(|()| receipt) }
}

impl<Address> Record<Address> {
    pub fn decide(&mut self, request: Uuid, object: Option<&str>) -> Result<(), Fault> {
        let open = self.latest.as_mut().filter(|held| held.id == request && held.outcome.is_none()).ok_or(Fault::Stale)?;
        let sent = open.receipt.as_ref().map(serde_path_to_error::deserialize::<_, Receipt>).transpose().map_err(|source| Fault::unusable("receipt", source));
        let next = match (object, sent) {
            (Some(object), sent) => {
                let (call, sent) = sent?.map_or((0, open.at), |receipt| (receipt.call, receipt.sent));
                Some(Receipt { call, sent, submission: Some(Submission::new(object, None)) })
            }
            (None, Ok(Some(Receipt { call, sent, .. }))) => call.checked_sub(1).map(|earlier| Receipt { call: earlier, sent, submission: None }),
            (None, Ok(None) | Err(_)) => None,
        };
        match next {
            Some(receipt) => open.receipt = Some(serde_json::to_value(receipt).map_err(|source| Fault::unusable("receipt", source))?),
            None => open.settle(Err("an operator found that it created nothing".to_owned())),
        }
        Ok(())
    }
}
