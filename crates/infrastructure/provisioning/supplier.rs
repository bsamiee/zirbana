use core::{mem, time::Duration};
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana_accounts::{
    CONCURRENT_READS, Identity, Lookup, NativeScope, ObjectReference, Observation, Operation, PollingBackoff, Progress, Provider, ProviderError, Refusal, Replay, Resource, Submission, Supplier,
    SyncStatus, is_same,
};

use crate::errors::{ChangeError, Failure, Fault, Pending};
use crate::execution::Step;
use crate::graph::Action;
use crate::record::{Record, Request};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Native = PartialEq + Resource + Serialize where for<'input> <Self as Resource>::Request<'input>: Clone;

// --- [RECEIPTS]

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
    object: Option<ObjectReference> = None,
    failure: Option<String> = None,
}

impl Receipt {
    fn stage(&self) -> Stage {
        match (self.sent, &self.submission) {
            (None, _) => Stage::Unsent,
            (Some(_), None) => Stage::Unanswered,
            (Some(_), Some(Submission { operation, .. })) => operation.clone().map_or(Stage::Accepted, Stage::Running),
        }
    }

    fn repeats(&self, replay: Replay, wall: Timestamp) -> bool { self.sent.is_some_and(|sent| replay.repeats(Duration::try_from(wall.duration_since(sent)).unwrap_or(Duration::MAX))) }

    fn acquired<T: Native>(&self, supplier: &dyn Supplier<T>, owner: Uuid, found: &Observation<T>) -> ObjectReference {
        let account = found.observed.native_account().map(str::to_owned).or_else(|| self.account.clone()).or_else(|| self.object.as_ref()?.account.clone());
        ObjectReference { identity: found.identity.clone(), owner: Some(owner), account, scope: Some(supplier.native_scope(Some(&found.location))) }
    }

    fn target(&self) -> Option<ObjectReference> { Some(ObjectReference { identity: self.target.clone()?, owner: None, account: self.account.clone(), scope: self.scope.clone() }) }
}

// --- [CALLS]

#[derive(Debug, Default)]
pub(crate) struct Calls {
    pub(crate) next: Option<usize> = Some(0),
    acquired: Option<(Acquisition, ObjectReference)>,
    identified: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum Acquisition {
    Adopted,
    Created,
}

impl From<Action> for Acquisition {
    fn from(action: Action) -> Self {
        match action {
            Action::Adopt => Self::Adopted,
            Action::Keep | Action::Check | Action::Create | Action::Read | Action::Update | Action::Replace | Action::Remove | Action::Run => Self::Created,
        }
    }
}

enum Mutation<'input, T: Resource> {
    Create(T::Request<'input>),
    Adopt { id: &'input str, lost: Option<Uuid> },
    Release(&'input ObjectReference),
    Update { object: &'input ObjectReference, change: T::Change<'input>, forced: Option<T::Change<'input>> },
    Remove(&'input ObjectReference),
}

impl<T: Native> Mutation<'_, T> {
    async fn observe(&self, supplier: &dyn Supplier<T>, request: Uuid, receipt: &Receipt) -> Result<(Option<Observation<T>>, SyncStatus), ProviderError> {
        Ok(match self {
            Self::Create(input) => {
                let found = match (&receipt.object, receipt.submission.as_ref().and_then(|submission| submission.id.as_deref())) {
                    (Some(object), _) => supplier.recorded(object).await?,
                    (None, Some(id)) => match supplier.read(Lookup::Id(id)).await? {
                        Some(found) if found.owner.is_none() && supplier.marks() => None,
                        Some(found) if !supplier.owns(&found, Some(request)) => return Err(supplier.provider().refuse(id, Refusal::Foreign)),
                        found => found,
                    },
                    (None, None) => supplier.recover(input, request).await?,
                };
                let status = found.as_ref().map_or(SyncStatus::OutOfSync, |found| if found.ready { SyncStatus::Synced } else { SyncStatus::Progressing });
                (found, status)
            }
            Self::Adopt { id, .. } => {
                let found = match receipt.target().as_ref().or(receipt.object.as_ref()) {
                    Some(object) => supplier.require(object).await?,
                    None => supplier.read(Lookup::Id(id)).await?.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent))?,
                };
                let status = if supplier.owns(&found, Some(request)) { SyncStatus::Synced } else { SyncStatus::OutOfSync };
                (Some(found), status)
            }
            Self::Release(object) => {
                let found = supplier.marked(object).await?;
                let status = found.as_ref().map_or(SyncStatus::Synced, |_| SyncStatus::OutOfSync);
                (found, status)
            }
            Self::Update { object, change, forced } => {
                let found = supplier.require(object).await?;
                let status = supplier.compare(&found, forced.as_ref().filter(|_| receipt.forced).unwrap_or(change)).status();
                (Some(found), status)
            }
            Self::Remove(object) => {
                let found = supplier.recorded(object).await?;
                let status = found.as_ref().map_or(SyncStatus::Synced, T::removal);
                (found, status)
            }
        })
    }

    async fn submit(&self, supplier: &dyn Supplier<T>, request: Uuid, receipt: &Receipt, observed: Option<&Observation<T>>) -> Result<Submission, ProviderError> {
        let present = |id: &str| observed.ok_or_else(|| supplier.provider().refuse(id, Refusal::Absent));
        match self {
            Self::Create(input) => supplier.create(input.clone(), request).await,
            Self::Adopt { id, lost } => supplier.adopt_observed(present(id)?, request, *lost).await,
            Self::Release(object) => match observed {
                Some(found) => supplier.release_observed(found).await,
                None => Ok(Submission::new(&object.identity.id, None)),
            },
            Self::Update { object, change, forced } => {
                let change = forced.as_ref().filter(|_| receipt.forced).unwrap_or(change);
                supplier.change_observed(present(&object.identity.id)?, supplier.owner(object)?, change, request).await
            }
            Self::Remove(object) => match observed {
                Some(found) => supplier.remove_observed(found, supplier.owner(object)?, request).await,
                None => Ok(Submission::new(&object.identity.id, None)),
            },
        }
    }
}

// --- [RECONCILIATION]

enum Stage {
    Superseded,
    Unsent,
    Unanswered,
    Running(Operation),
    Accepted,
    Observed,
    Failed(String),
}

enum Evidence<T> {
    Elapsed,
    Progress(Progress),
    Object { found: Option<Observation<T>>, status: SyncStatus },
    Lost(ProviderError),
    Accepted,
    Refused(ProviderError),
    Unforced { refusal: Option<ProviderError> },
}

enum Command {
    Poll(Operation),
    Observe,
    Pause(Duration),
    Submit { after: Option<Duration> },
    Force { refusal: Option<ProviderError> },
    Finish,
    Reject(Rejection),
    Leave(Fault),
}

enum Rejection {
    Refused(ProviderError),
    Reported(String),
}

struct Reconciliation<T> {
    receipt: Receipt,
    stage: Stage,
    replay: Option<Replay>,
    begun: Instant,
    contact: Option<Instant>,
    force_after: Option<Duration>,
    before: Option<Observation<T>>,
    observation: Option<Observation<T>>,
    backoff: PollingBackoff,
}

impl<T: Native> Reconciliation<T> {
    fn resume(recorded: Option<Receipt>, call: usize, mutation: &Mutation<'_, T>, supplier: &dyn Supplier<T>, limit: Duration) -> Result<Self, Fault> {
        let (begun, wall) = (Instant::now(), Timestamp::now());
        let (stage, receipt) = match recorded.filter(|receipt| receipt.call >= call) {
            Some(Receipt { call: later, object, .. }) if later > call => (Stage::Superseded, Receipt { call, object, .. }),
            Some(receipt) => (receipt.stage(), receipt),
            None => (Stage::Unsent, Receipt { call, .. }),
        };
        let has_force = matches!(mutation, Mutation::Update { forced: Some(_), .. });
        (has_force || !receipt.forced).ok_or(Fault::Stale)?;
        let is_identified = matches!(stage, Stage::Unsent) || receipt.target.is_some() || receipt.object.is_some();
        (is_identified || !matches!(mutation, Mutation::Adopt { .. })).ok_or_else(|| Fault::Unresolved("the sent adoption has no recorded native identity".to_owned()))?;
        let force_after = (has_force && !receipt.forced).then(|| limit / 2);
        let contact = receipt.sent.and_then(|sent| begun.checked_sub(Duration::try_from(wall.duration_since(sent)).unwrap_or_default()));
        let replay = matches!(mutation, Mutation::Create(_)).then(|| supplier.replay());
        Ok(Self { receipt, stage, replay, begun, contact, force_after, before: None, observation: None, backoff: PollingBackoff::default() })
    }

    fn step(&mut self, evidence: Evidence<T>, now: Instant, wall: Timestamp) -> Command {
        match evidence {
            Evidence::Elapsed | Evidence::Unforced { refusal: None } => self.look(),
            Evidence::Progress(progress) => self.progressed(progress, now),
            Evidence::Object { found, status } => match self.replay {
                Some(replay) => self.created(found, replay, now, wall),
                None => self.changed(found, status, now),
            },
            Evidence::Accepted => self.accepted(now),
            Evidence::Refused(error) => {
                let is_declined = error.refusal().is_some() || error.status().is_some_and(|status| matches!(status.as_u16(), 400 | 405 | 409 | 422 | 501));
                match self.force_after.take_if(|_| is_declined) {
                    Some(_) => Command::Force { refusal: Some(error) },
                    None => Command::Reject(Rejection::Refused(error)),
                }
            }
            Evidence::Lost(error) | Evidence::Unforced { refusal: Some(error) } => Command::Reject(Rejection::Refused(error)),
        }
    }

    fn look(&self) -> Command {
        match &self.stage {
            Stage::Running(operation) => Command::Poll(operation.clone()),
            Stage::Superseded | Stage::Unsent | Stage::Unanswered | Stage::Accepted | Stage::Observed | Stage::Failed(_) => Command::Observe,
        }
    }

    fn progressed(&mut self, progress: Progress, now: Instant) -> Command {
        self.contact = Some(now);
        self.stage = match progress {
            Progress::Pending { .. } if self.force_in(now).is_some_and(|left| left.is_zero()) => return Command::Observe,
            Progress::Pending { after } => return self.wait(after, now),
            Progress::Awaiting(step) => return Command::Leave(Fault::Unfinished(Pending::Awaiting(step))),
            Progress::Failed { reason } => Stage::Failed(reason),
            Progress::Ending { .. } => Stage::Superseded,
            Progress::Finished => Stage::Accepted,
            Progress::Expired if self.receipt.submission.as_ref().is_some_and(|submission| submission.id.is_some()) => Stage::Accepted,
            Progress::Expired => Stage::Unanswered,
        };
        Command::Observe
    }

    fn accepted(&mut self, now: Instant) -> Command {
        if !matches!(self.stage, Stage::Unanswered) {
            self.backoff = PollingBackoff::default();
        }
        (self.stage, self.contact, self.before) = (self.receipt.stage(), Some(now), self.observation.take());
        self.look()
    }

    fn created(&mut self, found: Option<Observation<T>>, replay: Replay, now: Instant, wall: Timestamp) -> Command {
        self.contact = found.as_ref().map(|_| now).or(self.contact);
        self.observation = found;
        match (&self.stage, &self.observation) {
            (Stage::Failed(reason), _) => Command::Reject(Rejection::Reported(reason.clone())),
            (_, Some(Observation { ready: true, .. })) => Command::Finish,
            (Stage::Running(_), _) => self.wait(None, now),
            (_, Some(Observation { failure: Some(reason), .. })) => Command::Reject(Rejection::Reported(reason.clone())),
            (Stage::Superseded, Some(_)) => self.wait(None, now),
            (_, Some(_)) => {
                self.stage = Stage::Observed;
                self.wait(None, now)
            }
            (Stage::Unsent, None) => Command::Submit { after: None },
            (Stage::Unanswered, None) if self.receipt.repeats(replay, wall) => Command::Submit { after: Some(self.backoff.after(None)) },
            (_, None) if self.is_recent(now) => self.wait(None, now),
            (Stage::Observed, None) => Command::Reject(Rejection::Reported("the supplier no longer reports the object".to_owned())),
            (Stage::Superseded | Stage::Unanswered | Stage::Accepted, None) => Command::Leave(Fault::Unresolved("the supplier reports no object for the request".to_owned())),
        }
    }

    fn changed(&mut self, found: Option<Observation<T>>, status: SyncStatus, now: Instant) -> Command {
        self.observation = found;
        match (&self.stage, status) {
            (_, SyncStatus::Synced) | (Stage::Superseded, _) => Command::Finish,
            (Stage::Failed(reason), _) => match self.force_after.take() {
                Some(_) => Command::Force { refusal: None },
                None => Command::Reject(Rejection::Reported(reason.clone())),
            },
            (Stage::Running(_), _) | (_, SyncStatus::Progressing) | (Stage::Accepted, SyncStatus::Refused(_)) => self.wait(None, now),
            (Stage::Accepted, SyncStatus::OutOfSync) if self.is_unchanged() || self.before.is_none() && self.is_recent(now) => self.wait(None, now),
            (Stage::Unanswered, SyncStatus::Refused(_)) if self.is_recent(now) => self.wait(None, now),
            (Stage::Unanswered, _) => Command::Submit { after: Some(self.backoff.after(None)) },
            (Stage::Unsent | Stage::Accepted | Stage::Observed, _) => Command::Submit { after: None },
        }
    }

    fn wait(&mut self, asked: Option<Duration>, now: Instant) -> Command {
        match self.force_in(now) {
            Some(Duration::ZERO) => {
                self.force_after = None;
                Command::Force { refusal: None }
            }
            left => Command::Pause(self.backoff.after(asked).min(left.unwrap_or(Duration::MAX))),
        }
    }

    fn force_in(&self, now: Instant) -> Option<Duration> { self.force_after.map(|after| after.saturating_sub(now.duration_since(self.begun))) }

    fn is_recent(&self, now: Instant) -> bool { self.contact.is_some_and(|contact| now.duration_since(contact) < Duration::from_mins(5)) }

    fn is_unchanged(&self) -> bool {
        self.before
            .as_ref()
            .zip(self.observation.as_ref())
            .is_some_and(|(before, current)| (&before.observed, &before.owner, before.ready, &before.failure) == (&current.observed, &current.owner, current.ready, &current.failure))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address> From<ProviderError> for Failure<Address, ProviderError> {
    fn from(error: ProviderError) -> Self { Self::Effect(error) }
}

impl<Address: Clone + Ord, E> Step<'_, Address, E> {
    pub fn identify(&mut self, object: &str) { self.calls.identified = Some(object.to_owned()); }

    pub fn supplier_call(&self) -> Result<Option<usize>, ChangeError<Address>> { Ok(self.receipt::<Receipt>()?.map(|receipt| receipt.call)) }

    pub async fn create<T: Native>(&mut self, supplier: &dyn Supplier<T>, request: T::Request<'_>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Create(request)).await
    }

    pub async fn adopt<T: Native>(&mut self, supplier: &dyn Supplier<T>, id: &str, lost: Option<Uuid>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Adopt { id, lost }).await
    }

    pub async fn release<T: Native>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference) -> Result<(), Failure<Address, ProviderError>> {
        self.reconcile(supplier, Mutation::Release(object)).await.map(drop)
    }

    pub async fn change<'input, T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        object: &'input ObjectReference,
        change: T::Change<'input>,
        forced: Option<T::Change<'input>>,
    ) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.require_observation(supplier, Mutation::Update { object, change, forced }).await
    }

    pub async fn remove<T: Native>(&mut self, supplier: &dyn Supplier<T>, object: &ObjectReference) -> Result<(), Failure<Address, ProviderError>> {
        self.reconcile(supplier, Mutation::Remove(object)).await.map(drop)
    }

    pub async fn abandoned<T: Native>(&mut self, supplier: &dyn Supplier<T>) -> Result<Vec<(Uuid, Observation<T>)>, Failure<Address, ProviderError>> {
        let observations = self.record.current.iter().chain(&self.record.abandoned).map(async |request| {
            let Some(Receipt { object: Some(object), failure, .. }) = request.rejection().map_err(|source| self.refused(Fault::malformed("receipt", source)))? else {
                return Ok::<_, Failure<Address, ProviderError>>(None);
            };
            let found = match supplier.recorded(&object).await {
                Err(error) if matches!(error.refusal(), Some(Refusal::Replaced | Refusal::Foreign)) => None,
                found => found?,
            };
            Ok(found.map(|found| (request.id, Observation { failure: found.failure.or(failure), ..found })))
        });
        let reading = stream::iter(observations).buffered(CONCURRENT_READS).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>();
        let found = self.bounded(reading).await??;
        self.record.abandoned.retain(|request| found.iter().any(|(id, _)| *id == request.id));
        Ok(found)
    }

    async fn require_observation<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: Mutation<'_, T>) -> Result<Observation<T>, Failure<Address, ProviderError>> {
        self.reconcile(supplier, mutation).await?.ok_or_else(|| self.refused(Fault::Stale).into())
    }

    async fn reconcile<T: Native>(&mut self, supplier: &dyn Supplier<T>, mutation: Mutation<'_, T>) -> Result<Option<Observation<T>>, Failure<Address, ProviderError>> {
        (self.request.outcome.is_none() || matches!(mutation, Mutation::Update { .. })).ok_or_else(|| self.refused(Fault::Stale))?;
        let call = self.calls.next.take().ok_or_else(|| self.unfinished(Pending::Underway))?;
        let recorded = self.receipt::<Receipt>()?;
        let is_creating = matches!(mutation, Mutation::Create(_)) && recorded.as_ref().is_some_and(|receipt| receipt.call == call);
        let mut identified = self.calls.identified.take_if(|_| is_creating);
        let recorded = match &identified {
            Some(object) => recorded.map(|receipt| Receipt { sent: receipt.sent.or(Some(self.request.at)), submission: Some(Submission::new(object, None)), ..receipt }),
            None => recorded,
        };
        let resumed = Reconciliation::resume(recorded, call, &mutation, supplier, self.time_remaining()?);
        let mut reconciliation = resumed.map_err(|fault| self.refused(fault))?;
        let receipt = &reconciliation.receipt;
        self.bounded(supplier.verify_scope(&format!("the order {}", self.request.id), receipt.account.as_deref(), receipt.scope.as_ref())).await??;
        let mut evidence = Evidence::Elapsed;
        loop {
            evidence = match reconciliation.step(evidence, Instant::now(), Timestamp::now()) {
                Command::Poll(operation) => Evidence::Progress(self.bounded(supplier.status(&operation)).await??),
                Command::Observe => {
                    let observed = self.observe(supplier, &mutation, &reconciliation).await?;
                    if let Evidence::Object { found: Some(_), .. } = &observed
                        && identified.take().is_some()
                    {
                        self.acknowledge(&reconciliation.receipt).await?;
                    }
                    observed
                }
                Command::Pause(wait) => {
                    self.pause(wait).await?;
                    Evidence::Elapsed
                }
                Command::Submit { after } => {
                    self.time_to_order()?;
                    if let Some(wait) = after {
                        self.pause(wait).await?;
                    }
                    self.dispatch(supplier, &mutation, &mut reconciliation).await?.map_or_else(Evidence::Refused, |()| Evidence::Accepted)
                }
                Command::Force { refusal } => {
                    let forced = Receipt { sent: Some(Timestamp::now()), submission: None, forced: true, ..reconciliation.receipt.clone() };
                    let original = mem::replace(&mut reconciliation.receipt, forced);
                    match self.dispatch(supplier, &mutation, &mut reconciliation).await? {
                        Ok(()) => Evidence::Accepted,
                        Err(_) => {
                            reconciliation.receipt = original;
                            self.acknowledge(&reconciliation.receipt).await?;
                            Evidence::Unforced { refusal }
                        }
                    }
                }
                Command::Finish => return self.finish(supplier, &mutation, reconciliation).await,
                Command::Reject(rejection) => return Err(self.reject(supplier, reconciliation, rejection).await?),
                Command::Leave(fault) => return Err(self.refused(fault).into()),
            };
        }
    }

    async fn observe<T: Native>(&self, supplier: &dyn Supplier<T>, mutation: &Mutation<'_, T>, reconciliation: &Reconciliation<T>) -> Result<Evidence<T>, Failure<Address, ProviderError>> {
        let receipt = &reconciliation.receipt;
        let (found, status) = match self.bounded(mutation.observe(supplier, self.request.id, receipt)).await? {
            Err(error) if matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced)) && self.request.receipt.is_some() && !reconciliation.is_recent(Instant::now()) =>
                return Ok(Evidence::Lost(error)),
            observed => observed?,
        };
        let is_in_scope = found.as_ref().is_none_or(|found| found.in_scope(supplier.provider(), receipt.account.as_deref(), receipt.scope.as_ref()));
        is_in_scope.ok_or_else(|| self.refused(Fault::Stale))?;
        Ok(Evidence::Object { found, status })
    }

    async fn dispatch<T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        mutation: &Mutation<'_, T>,
        reconciliation: &mut Reconciliation<T>,
    ) -> Result<Result<(), ProviderError>, Failure<Address, ProviderError>> {
        self.time_to_order()?;
        match (&reconciliation.stage, mutation) {
            (Stage::Unsent, _) => reconciliation.receipt = self.prepare(supplier, mutation, reconciliation).await?,
            (Stage::Unanswered, Mutation::Adopt { .. } | Mutation::Release(_) | Mutation::Update { .. } | Mutation::Remove(_)) =>
                match self.bounded(mutation.observe(supplier, self.request.id, &reconciliation.receipt)).await? {
                    Err(error) if error.is_rejected() => return Ok(Err(error)),
                    observed => reconciliation.observation = observed?.0,
                },
            (Stage::Unanswered, Mutation::Create(_)) | (Stage::Superseded | Stage::Running(_) | Stage::Accepted | Stage::Observed | Stage::Failed(_), _) => (),
        }
        reconciliation.receipt.object = self.calls.acquired.as_ref().map(|(_, object)| object.clone());
        self.intend(&reconciliation.receipt).await?;
        let is_repeated = matches!((&reconciliation.stage, mutation), (Stage::Unanswered, Mutation::Create(_)));
        (!is_repeated || reconciliation.receipt.repeats(supplier.replay(), Timestamp::now())).ok_or_else(|| self.refused(Fault::Unresolved("the order's replay period ended".to_owned())))?;
        let submission = match self.before_deadline(mutation.submit(supplier, self.request.id, &reconciliation.receipt, reconciliation.observation.as_ref())).await? {
            Err(error) if error.is_rejected() && !is_repeated => return Ok(Err(error)),
            submission => submission?,
        };
        reconciliation.receipt.submission = Some(submission);
        self.acknowledge(&reconciliation.receipt).await?;
        self.submitted(reconciliation.receipt.submission.as_ref().and_then(|submission| submission.id.as_deref()));
        Ok(Ok(()))
    }

    async fn prepare<T: Native>(&self, supplier: &dyn Supplier<T>, mutation: &Mutation<'_, T>, reconciliation: &Reconciliation<T>) -> Result<Receipt, Failure<Address, ProviderError>> {
        let Reconciliation { receipt, observation, .. } = reconciliation;
        let reviewed = self.change.observed.as_ref().filter(|_| receipt.call == 0 || self.request.receipt.is_none());
        let live = reviewed.and(observation.as_ref()).map(|found| serde_json::to_value(&found.observed)).transpose().map_err(|source| self.refused(Fault::malformed("observation", source)))?;
        reviewed.zip(live).is_none_or(|(reviewed, live)| matches_reviewed_fields(reviewed, &live)).ok_or_else(|| self.refused(Fault::Stale))?;
        let account = match observation.as_ref().and_then(|found| found.observed.native_account()) {
            Some(account) => Some(account.to_owned()),
            None => self.bounded(supplier.account()).await??,
        };
        let target = match mutation {
            Mutation::Adopt { .. } => observation.as_ref().map(|found| found.identity.clone()),
            Mutation::Create(_) | Mutation::Release(_) | Mutation::Update { .. } | Mutation::Remove(_) => None,
        };
        self.time_to_order()?;
        Ok(Receipt { sent: Some(Timestamp::now()), account, scope: Some(supplier.native_scope(observation.as_ref().map(|found| &found.location))), target, ..receipt.clone() })
    }

    async fn intend(&mut self, receipt: &Receipt) -> Result<(), ChangeError<Address>> {
        if self.request.outcome.is_none() {
            self.commit(receipt).await?;
        }
        if self.change.recorded && self.request.outcome.is_none() { Ok(()) } else { self.admit().await.map(drop) }
    }

    async fn acknowledge(&mut self, receipt: &Receipt) -> Result<(), ChangeError<Address>> { if self.request.outcome.is_none() { self.submit(receipt).await } else { Ok(()) } }

    async fn finish<T: Native>(
        &mut self,
        supplier: &dyn Supplier<T>,
        mutation: &Mutation<'_, T>,
        Reconciliation { receipt, observation, .. }: Reconciliation<T>,
    ) -> Result<Option<Observation<T>>, Failure<Address, ProviderError>> {
        match (mutation, &observation) {
            (Mutation::Create(_), Some(found)) => self.calls.acquired = Some((Acquisition::Created, receipt.acquired(supplier, self.request.id, found))),
            (Mutation::Adopt { .. }, Some(found)) => {
                let object = self.bounded(supplier.record(found, Some(self.request.id))).await??;
                self.calls.acquired = Some((Acquisition::Adopted, object));
            }
            (Mutation::Remove(object), _) => self.record.abandoned.retain(|request| Some(request.id) != object.owner),
            (Mutation::Create(_) | Mutation::Adopt { .. }, None) | (Mutation::Release(_) | Mutation::Update { .. }, _) => (),
        }
        self.calls.next = Some(receipt.call + 1);
        Ok(observation)
    }

    async fn reject<T: Native>(&mut self, supplier: &dyn Supplier<T>, reconciliation: Reconciliation<T>, rejection: Rejection) -> Result<Failure<Address, ProviderError>, ChangeError<Address>> {
        let Reconciliation { receipt, observation, replay, .. } = reconciliation;
        let (reason, failed, failure) = match rejection {
            Rejection::Refused(error) => (Report::new(&error).to_string(), None, Failure::Effect(error)),
            Rejection::Reported(reason) => (reason.clone(), replay.and(observation), self.refused(Fault::Rejected(reason)).into()),
        };
        let next = receipt.call + 1;
        if self.request.outcome.is_none() {
            let left = failed.map(|found| (Acquisition::Created, receipt.acquired(supplier, self.request.id, &found)));
            let receipt = Receipt { failure: left.as_ref().map(|_| reason.clone()), ..receipt };
            let acquired = self.calls.acquired.take().or(left);
            let object = acquired.as_ref().map(|(_, object)| object.clone());
            self.request.submit(&Receipt { object, ..receipt }).map_err(|fault| self.refused(fault))?;
            self.request.end(Err(reason));
            self.record.retain(self.request.clone(), acquired.map(|(acquisition, _)| acquisition));
            self.save().await?;
        }
        self.calls.next = Some(next);
        Ok(failure)
    }
}

fn matches_reviewed_fields(reviewed: &Value, live: &Value) -> bool {
    match (reviewed, live) {
        (Value::Object(reviewed), Value::Object(live)) => reviewed.iter().all(|(name, reviewed)| live.get(name).is_some_and(|live| matches_reviewed_fields(reviewed, live))),
        _ => reviewed == live,
    }
}

impl<Address> Request<Address> {
    fn rejection(&self) -> Result<Option<Receipt>, serde_path_to_error::Error<serde_json::Error>> {
        self.outcome.as_ref().filter(|outcome| outcome.result.is_err()).map_or(Ok(None), |_| self.receipt())
    }

    pub fn object(&self) -> Result<Option<ObjectReference>, serde_path_to_error::Error<serde_json::Error>> { self.rejection().map(|receipt| receipt.and_then(|receipt| receipt.object)) }

    pub fn claims_supplier<T>(&self, provider: Provider, account: Option<&str>, found: &Observation<T>) -> Result<bool, serde_path_to_error::Error<serde_json::Error>> {
        Ok(found.is_owned_by(self.id)
            && self.receipt::<Receipt>()?.is_some_and(|receipt| match &receipt.object {
                Some(object) => object.account.as_deref() == account && object.matches(provider, account, found),
                None =>
                    receipt.sent.is_some()
                        && receipt.account.as_deref() == account
                        && receipt.scope.as_ref().is_some_and(|scope| scope.contains(provider, &found.location))
                        && receipt.target.as_ref().is_none_or(|target| found.is(provider, target))
                        && receipt.submission.as_ref().and_then(|submission| submission.id.as_deref()).is_none_or(|id| is_same(provider, &found.identity.id, id)),
            }))
    }
}

impl<Address: Clone> Record<Address> {
    pub fn abandon(&mut self, request: Uuid, reason: String) -> Result<(), Fault> {
        let mut open = self.open().filter(|open| open.id == request).cloned().ok_or(Fault::Stale)?;
        let receipt = open.receipt::<Receipt>().map_err(|source| Fault::malformed("receipt", source))?.ok_or(Fault::Stale)?;
        let acquisition = receipt.object.map(|_| open.action.into());
        open.end(Err(reason));
        self.retain(open, acquisition);
        Ok(())
    }

    fn retain(&mut self, rejected: Request<Address>, acquisition: Option<Acquisition>) {
        self.latest = None;
        match (acquisition, &self.current) {
            (Some(Acquisition::Created), Some(_)) => self.abandoned.push(rejected),
            (Some(Acquisition::Created | Acquisition::Adopted), _) => self.current = Some(rejected),
            (None, _) => self.latest = Some(rejected),
        }
    }
}
