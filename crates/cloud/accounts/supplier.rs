use core::{fmt::Debug, future::ready, ops::ControlFlow, time::Duration};

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt, future::BoxFuture, future::join_all, stream};
use uuid::Uuid;

use crate::comparison::{Comparison, SyncStatus};
use crate::errors::{ProviderError, Refusal, present};
use crate::operations::{Operation, OperationReceipt, Progress};
use crate::orders::{Guarantees, Recovery, Submission};
use crate::polling::{Deadline, Limits, Pending};
use crate::provider::Provider;
use crate::reconciliation::{Intent, Order};
use crate::resource::{Discovery, Holder, Location, Lookup, NativeScope, ObjectReference, Observation, Owner, Ownership, Resource, UNOWNED};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNTS]

#[async_trait]
pub trait Scope: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

    fn limits(&self) -> Limits { Limits::default() }

    fn native_scope(&self, observed: Option<&Location>) -> NativeScope {
        let selected = self.location();
        let region = observed.and_then(|location| location.region.as_ref()).or(selected.region.as_ref()).cloned();
        let zone = observed.and_then(|location| location.zone.as_ref()).or(selected.zone.as_ref()).cloned();
        NativeScope { provider: self.provider().to_string(), location: Location { region, zone } }
    }

    fn region(&self) -> Result<&str, ProviderError> { self.location().region(self.provider()).ok_or_else(|| self.provider().refuse("the request", "it needs a region")) }

    async fn account(&self) -> Result<Option<String>, ProviderError>;

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> { Ok(self.account().await?.as_deref() == Some(account)) }

    async fn verify_scope(&self, subject: &str, account: Option<&str>, scope: Option<&NativeScope>) -> Result<(), ProviderError> {
        scope.is_none_or(|scope| scope.contains(self.provider(), self.location())).ok_or_else(|| self.provider().refuse(subject, "it was recorded at another provider or location"))?;
        let Some(account) = account else { return Ok(()) };
        let unknown = "the login in use is not known to reach that account";
        self.reaches(account).await?.ok_or_else(|| self.provider().refuse(format_args!("{subject} of account {account}"), unknown))
    }

    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        Err(self.provider().refuse(receipt, "the provider names no operation. Read the resource until it settles"))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let reports = operation.receipts().map(|receipt| self.progress(receipt));
        join_all(reports).await.into_iter().try_fold(Progress::Finished, |batch, report| report.map(|progress| batch.combine(progress)))
    }

    async fn finish(&self, operation: Option<&Operation>, action: &'static str, within: Duration) -> Result<(), ProviderError> {
        let Some(operation) = operation else { return Ok(()) };
        let failed = |reason: String| ProviderError::sdk(self.provider(), action)(reason);
        let observed = |progress: Result<Progress, ProviderError>| match progress.map_err(ProviderError::unconfirmed)? {
            Progress::Pending { after } => Ok(ControlFlow::Continue(Pending { reason: failed(format!("{operation} is unfinished")).unconfirmed(), after })),
            Progress::Failed { reason } => Err(failed(reason)),
            Progress::Awaiting(step) => Err(failed(step).unconfirmed()),
            Progress::Finished | Progress::Expired | Progress::Ending { .. } => Ok(ControlFlow::Break(())),
        };
        let expired = |last: Option<ProviderError>| last.unwrap_or_else(|| failed(format!("nothing answered about {operation}")).unconfirmed());
        Deadline::with(within, self.limits().pauses).poll(|| self.status(operation).map(&observed), expired).await
    }
}

// --- [SUPPLIERS]

#[async_trait]
pub trait Supplier<T: Resource>: Scope {
    fn guarantees(&self) -> Guarantees;

    fn capabilities(&self) -> T::Capabilities { T::Capabilities::default() }

    fn list(&self) -> Discovery<'_, T>;

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { lookup.select(self.provider(), self.list()).await }

    async fn find_order(&self, _: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> {
        match self.guarantees().ownership {
            Ownership::Writable | Ownership::ReadOnly => self.find(Lookup::Owner(owner)).await,
            Ownership::Unrecorded => Ok(None),
        }
    }

    async fn create(&self, _: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(self.provider().uncreatable(owner)) }

    async fn mark(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn apply(&self, found: &Observation<T>, _: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }
}

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn discover(&self) -> Discovery<'_, T> { self.list().try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).boxed() }

    #[must_use]
    pub fn compare(&self, found: &Observation<T>, change: &T::Change<'_>) -> Comparison { T::compare(found, change, self.provider(), self.capabilities()) }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        match self.find(lookup).await?.map(|found| self.placed(lookup, found)).transpose()? {
            Some(found) if matches!(lookup, Lookup::Owner(owner) if !found.is_owned_by(owner)) => Err(self.provider().refuse(lookup, Refusal::Foreign)),
            found => Ok(found),
        }
    }

    pub async fn recover(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Recovery<T>, ProviderError> {
        let Guarantees { ownership, idempotency } = self.guarantees();
        let lookup = Lookup::Owner(owner);
        match self.find_order(request, owner).await?.map(|found| self.placed(lookup, found)).transpose()? {
            None => Ok(Recovery::Absent(idempotency)),
            Some(found) if found.is_owned_by(owner) => Ok(Recovery::Object(found)),
            Some(found) if found.owner.is_none() && ownership != Ownership::Writable => Ok(Recovery::Candidate(found)),
            Some(_) => Err(self.provider().refuse(lookup, Refusal::Foreign)),
        }
    }

    fn placed(&self, lookup: Lookup<'_>, found: Observation<T>) -> Result<Observation<T>, ProviderError> {
        self.location().contains(self.provider(), &found.location).then_some(found).ok_or_else(|| self.provider().refuse(lookup, "it is outside the selected region or zone"))
    }

    pub async fn order(
        &self,
        request: &T::Request<'_>,
        owner: Uuid,
        earlier: Option<Duration>,
        changes: &[T::Change<'_>],
        within: Duration,
    ) -> Result<(ObjectReference, Observation<T>), ProviderError> {
        let deadline = Deadline::with(within, self.limits().pauses);
        let order = earlier.map_or_else(|| Order::new(owner), |elapsed| Order::sent(owner, elapsed));
        let found = self.reconcile(Intent::Create(request), order, "provide the object", deadline).await?;
        let reference = self.record(&found, Some(owner)).await.map_err(ProviderError::unconfirmed)?;
        let settle =
            |_, (index, change): (usize, _)| self.settle(&reference, change, Uuid::new_v5(&owner, &index.to_be_bytes()), deadline.left()).map(|settled| settled.map_err(ProviderError::unconfirmed));
        let found = stream::iter(changes.iter().enumerate().map(Ok)).try_fold(found, settle).await?;
        Ok((reference, found))
    }

    pub async fn record(&self, found: &Observation<T>, owner: Option<Uuid>) -> Result<ObjectReference, ProviderError> {
        let account = match found.observed.native_account() {
            Some(account) => Some(account.to_owned()),
            None => self.account().await?,
        };
        Ok(ObjectReference { account, scope: Some(self.native_scope(Some(&found.location))), ..ObjectReference::new::<T>(found.identity.clone(), owner) })
    }

    pub async fn require(&self, held: &ObjectReference) -> Result<Observation<T>, ProviderError> {
        self.recorded(held).await?.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Absent))
    }

    #[must_use]
    pub fn owns(&self, found: &Observation<T>, owner: Option<Uuid>) -> bool { owner.is_none_or(|owner| self.adoption(found, owner, None) == SyncStatus::Synced) }

    #[must_use]
    pub fn adoption(&self, found: &Observation<T>, owner: Uuid, lost: Option<Uuid>) -> SyncStatus {
        let ownership = self.guarantees().ownership;
        match Holder::of(found.owner.as_ref(), ownership, |request| request == Some(owner)) {
            Holder::Another(previous) if ownership == Ownership::Writable && lost == Some(previous) => SyncStatus::OutOfSync,
            holder => holder.adoption(),
        }
    }

    pub async fn adopt(&self, held: &ObjectReference, lost: Option<Uuid>) -> Result<Submission, ProviderError> {
        let (owner, found) = (self.owner(held)?, held.identity.confirm(self.provider(), self.lookup(held).await?)?);
        self.submit(&found, self.adoption(&found, owner, lost), self.mark(&found, owner)).await
    }

    pub async fn marked(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        let is_marked = |found: &Observation<T>| found.is(self.provider(), &held.identity) && held.owner.is_some_and(|owner| found.is_owned_by(owner));
        match self.guarantees().ownership {
            Ownership::Writable => Ok(self.lookup(held).await?.filter(is_marked)),
            Ownership::ReadOnly | Ownership::Unrecorded => Ok(None),
        }
    }

    pub async fn release(&self, held: &ObjectReference) -> Result<Submission, ProviderError> {
        let operation = match self.marked(held).await? {
            Some(found) => self.mark(&found, Owner::NOBODY).await?,
            None => None,
        };
        Ok(Submission::new(&held.identity.id, operation))
    }

    pub async fn change(&self, held: &ObjectReference, change: &T::Change<'_>, request: Uuid) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        self.change_observed(&self.require(held).await?, owner, change, request).await
    }

    pub async fn settle(&self, reference: &ObjectReference, change: &T::Change<'_>, request: Uuid, within: Duration) -> Result<Observation<T>, ProviderError> {
        self.owner(reference)?;
        let intent = Intent::Change { object: reference, change, forced: None };
        self.reconcile(intent, Order::new(request), "change the resource", Deadline::with(within, self.limits().pauses)).await
    }

    pub fn change_observed<'input, 'change: 'input>(
        &'input self,
        found: &'input Observation<T>,
        owner: Uuid,
        change: &'input T::Change<'change>,
        request: Uuid,
    ) -> BoxFuture<'input, Result<Submission, ProviderError>> {
        self.submit(found, self.permitted(found, owner, || self.compare(found, change).status()), self.apply(found, change, request)).boxed()
    }

    pub async fn remove(&self, held: &ObjectReference, request: Uuid) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        match self.identified(held).await? {
            Some(found) => self.remove_observed(&found, owner, request).await,
            None => Ok(Submission::new(&held.identity.id, None)),
        }
    }

    pub fn remove_observed<'input>(&'input self, found: &'input Observation<T>, owner: Uuid, request: Uuid) -> BoxFuture<'input, Result<Submission, ProviderError>> {
        let remove = self.delete(found, request).map(|answer| present(answer).map(Option::flatten));
        self.submit(found, self.permitted(found, owner, || T::removal(found)), remove).boxed()
    }

    fn permitted(&self, found: &Observation<T>, owner: Uuid, status: impl FnOnce() -> SyncStatus) -> SyncStatus {
        if self.owns(found, Some(owner)) { status() } else { SyncStatus::Refused(Refusal::Foreign) }
    }

    async fn submit(&self, found: &Observation<T>, status: SyncStatus, send: impl Future<Output = Result<Option<Operation>, ProviderError>> + Send) -> Result<Submission, ProviderError> {
        let operation = match status {
            SyncStatus::Synced | SyncStatus::Progressing => None,
            SyncStatus::OutOfSync => send.await?,
            SyncStatus::Refused(refusal) => return Err(self.provider().refuse(&found.identity.id, refusal)),
        };
        Ok(Submission::new(&found.identity.id, operation))
    }

    async fn lookup(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        held.is_of::<T>().ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Invalid("it was recorded as another kind of object")))?;
        self.verify_scope(&held.identity.id, held.account.as_deref(), held.scope.as_ref()).await?;
        let found = self.read(Lookup::Id(&held.identity.id)).await?;
        let matches = found.as_ref().is_none_or(|found| found.in_scope(self.provider(), held.account.as_deref(), held.scope.as_ref()));
        matches.then_some(found).ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Replaced))
    }

    async fn identified(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        match self.lookup(held).await? {
            Some(found) if !found.is(self.provider(), &held.identity) => Err(self.provider().refuse(&held.identity.id, Refusal::Replaced)),
            found => Ok(found),
        }
    }

    pub async fn recorded(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        match self.identified(held).await? {
            Some(found) if !self.owns(&found, held.owner) => Err(self.provider().refuse(&held.identity.id, Refusal::Foreign)),
            found => Ok(found),
        }
    }

    pub fn owner(&self, held: &ObjectReference) -> Result<Uuid, ProviderError> { held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, UNOWNED)) }
}
