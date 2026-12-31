use core::{fmt::Debug, future::ready, ops::ControlFlow, time::Duration};

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt, future::BoxFuture, future::join_all, stream};
use serde_json::Value;
use uuid::Uuid;

use crate::comparison::{Comparison, SyncStatus};
use crate::errors::{ProviderError, Refusal};
use crate::operations::{Operation, Progress};
use crate::orders::{Guarantees, Intent, Submission};
use crate::polling::{Deadline, Limits, Pending};
use crate::provider::Provider;
use crate::resource::{Discovery, Holder, Location, Lookup, NativeScope, ObjectReference, Observation, Owner, Ownership, Resource};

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
        NativeScope { provider: self.provider().name(), location: Location { region, zone } }
    }

    fn region(&self) -> Result<&str, ProviderError> { self.location().region.as_deref().ok_or_else(|| self.provider().refuse("the request", "it needs a region")) }

    async fn account(&self) -> Result<Option<String>, ProviderError>;

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> { Ok(self.account().await?.as_deref() == Some(account)) }

    async fn verify_scope(&self, subject: &str, account: Option<&str>, scope: Option<&NativeScope>) -> Result<(), ProviderError> {
        scope.is_none_or(|scope| scope.contains(self.provider(), self.location())).ok_or_else(|| self.provider().refuse(subject, "it was recorded at another provider or location"))?;
        let Some(account) = account else { return Ok(()) };
        let unknown = "the login in use is not known to reach that account";
        self.reaches(account).await?.ok_or_else(|| self.provider().refuse(format_args!("{subject} of account {account}"), unknown))
    }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        Err(self.provider().refuse(format_args!("operation {receipt}"), "the provider names no operation. Read the resource until it settles"))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let reports = operation.0.iter().map(|receipt| self.progress(receipt));
        join_all(reports).await.into_iter().try_fold(Progress::Finished, |batch, report| report.map(|progress| batch.combine(progress)))
    }

    async fn finish(&self, operation: &Operation, action: &'static str, within: Duration) -> Result<(), ProviderError> {
        if operation.is_finished() {
            return Ok(());
        }
        let failed = |reason: String| ProviderError::sdk(self.provider(), action)(reason);
        let observed = |progress: Result<Progress, ProviderError>| match progress.map_err(ProviderError::unconfirmed)? {
            Progress::Pending { after } => Ok(ControlFlow::Continue(Pending { reason: failed(format!("{operation} is unfinished")).unconfirmed(), after })),
            Progress::Failed { reason } => Err(failed(reason)),
            Progress::Awaiting(step) => Err(failed(step).unconfirmed()),
            Progress::Finished | Progress::Expired | Progress::Ending => Ok(ControlFlow::Break(())),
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

    fn check(&self, _: &T::Request<'_>) -> Result<(), ProviderError> { Ok(()) }

    async fn find_order(&self, _: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> {
        match self.guarantees().ownership {
            Ownership::Writable | Ownership::ReadOnly => self.find(Lookup::Owner(owner)).await,
            Ownership::Unrecorded => Ok(None),
        }
    }

    async fn create(&self, _: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(self.provider().uncreatable(owner)) }

    async fn mark(&self, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn apply(&self, found: &Observation<T>, _: &T::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }
}

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn discover(&self) -> Discovery<'_, T> { self.list().try_filter(|found| ready(self.location().contains(&found.location))).boxed() }

    pub fn compare(&self, found: &Observation<T>, change: &T::Change<'_>) -> Comparison { T::compare(found, change, self.capabilities()) }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { self.confirm(lookup, self.find(lookup).await?) }

    pub async fn recover(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.confirm(Lookup::Owner(owner), self.find_order(request, owner).await?) }

    fn confirm(&self, lookup: Lookup<'_>, found: Option<Observation<T>>) -> Result<Option<Observation<T>>, ProviderError> {
        let Some(found) = found else { return Ok(None) };
        let refusal = match lookup {
            _ if !self.location().contains(&found.location) => Some(Refusal::Invalid("it is outside the selected region or zone")),
            Lookup::Id(_) => None,
            Lookup::Owner(owner) => match self.holder_for(&found, owner) {
                Holder::Project => None,
                Holder::Unrecorded => Some(Refusal::Unproven),
                Holder::Another(_) | Holder::Other(_) | Holder::Nobody => Some(Refusal::Foreign),
            },
        };
        match refusal {
            Some(refusal) => Err(self.provider().refuse(&found.identity.id, refusal)),
            None => Ok(Some(found)),
        }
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
        let found = self.reconcile(Intent::Create(request), owner, earlier, "provide the object", deadline).await?;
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

    pub fn owns(&self, found: &Observation<T>, owner: Option<Uuid>) -> bool { owner.is_none_or(|owner| self.adoption(found, owner, None) == SyncStatus::Synced) }

    pub fn adoption(&self, found: &Observation<T>, owner: Uuid, lost: Option<Uuid>) -> SyncStatus {
        match self.holder_for(found, owner) {
            Holder::Another(previous) if self.guarantees().ownership == Ownership::Writable && lost == Some(previous) => SyncStatus::OutOfSync,
            holder => holder.adoption(),
        }
    }

    fn holder_for(&self, found: &Observation<T>, owner: Uuid) -> Holder { Holder::of(found.owner.as_ref(), self.guarantees().ownership, |request| request == Some(owner)) }

    pub fn submit<'call, 'input: 'call>(&'call self, intent: &'call Intent<'_, 'input, T>, found: Option<&'call Observation<T>>, request: Uuid) -> BoxFuture<'call, Result<Submission, ProviderError>> {
        let id = found.map(|found| found.identity.id.as_str()).or_else(|| intent.id());
        match intent.compare(self, found, request).status() {
            SyncStatus::OutOfSync => intent.send(self, found, request).boxed(),
            SyncStatus::Synced | SyncStatus::Progressing => ready(Ok(Submission { id: id.map(str::to_owned), operation: Operation::default() })).boxed(),
            SyncStatus::Refused(refusal) => ready(Err(self.provider().refuse(id.unwrap_or(T::KIND), refusal))).boxed(),
        }
    }

    pub async fn adopt(&self, held: &ObjectReference, lost: Option<Uuid>) -> Result<Submission, ProviderError> {
        let owner = held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::UNOWNED))?;
        let found = self.require(&ObjectReference { owner: None, ..held.clone() }).await?;
        self.submit(&Intent::Adopt { id: &held.identity.id, lost }, Some(&found), owner).await
    }

    pub async fn release(&self, held: &ObjectReference) -> Result<Submission, ProviderError> { self.submit(&Intent::Release(held), self.marked(held).await?.as_ref(), Owner::NOBODY).await }

    pub async fn change(&self, held: &ObjectReference, change: &T::Change<'_>, request: Uuid) -> Result<Submission, ProviderError> {
        self.submit(&Intent::Change { object: held, change, forced: None }, self.lookup(held).await?.as_ref(), request).await
    }

    pub async fn remove(&self, held: &ObjectReference, request: Uuid) -> Result<Submission, ProviderError> { self.submit(&Intent::Remove(held), self.lookup(held).await?.as_ref(), request).await }

    pub async fn settle(&self, reference: &ObjectReference, change: &T::Change<'_>, request: Uuid, within: Duration) -> Result<Observation<T>, ProviderError> {
        let intent = Intent::Change { object: reference, change, forced: None };
        self.reconcile(intent, request, None, "change the resource", Deadline::with(within, self.limits().pauses)).await
    }

    pub async fn recorded(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        let found = self.lookup(held).await?;
        match found.as_ref().and_then(|found| self.conflict(held, found)) {
            Some(refusal) => Err(self.provider().refuse(&held.identity.id, refusal)),
            None => Ok(found),
        }
    }

    pub(crate) async fn marked(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        match self.guarantees().ownership {
            Ownership::Writable => self.lookup(held).await,
            Ownership::ReadOnly | Ownership::Unrecorded => Ok(None),
        }
    }

    pub(crate) fn permitted(&self, held: &ObjectReference, found: &Observation<T>, comparison: Comparison) -> Comparison {
        let unowned = || (held.owner.is_none() && comparison.status() == SyncStatus::OutOfSync).then_some(Refusal::UNOWNED);
        Comparison { refusal: self.conflict(held, found).or_else(unowned).or(comparison.refusal), ..comparison }
    }

    pub(crate) fn conflict(&self, held: &ObjectReference, found: &Observation<T>) -> Option<Refusal> {
        let is_same = held.matches(self.provider(), found.observed.native_account().or(held.account.as_deref()), found);
        (!is_same).then_some(Refusal::Replaced).or_else(|| (!self.owns(found, held.owner)).then_some(Refusal::Foreign))
    }

    async fn lookup(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        held.is_of::<T>().ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Invalid("it was recorded as another kind of object")))?;
        self.verify_scope(&held.identity.id, held.account.as_deref(), held.scope.as_ref()).await?;
        self.read(Lookup::Id(&held.identity.id)).await
    }
}
