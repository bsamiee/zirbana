use core::any::{Any, TypeId};
use core::{fmt::Debug, future::ready, ops::ControlFlow, time::Duration};
use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt, future::BoxFuture, future::OptionFuture, stream, stream::BoxStream};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::comparison::{Comparison, SyncStatus};
use crate::errors::{ProviderError, Refusal, present};
use crate::polling::{Deadline, Pending};
use crate::provider::{Operation, OperationReceipt, Progress, Provider, Replay, Submission};
use crate::resource::{Discovery, Location, Lookup, NativeScope, ObjectReference, Observation, Owner};
use crate::survey::Holder;

// --- [VALUES] --------------------------------------------------------------------------

pub const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixed(!);

impl From<Fixed> for &'static str {
    fn from(change: Fixed) -> Self { match change.0 {} }
}

pub trait Resource: Debug + Send + Sync + Sized + 'static {
    type Request<'input>: Send + Sync;
    type Change<'input>: Debug + Send + Sync;
    type Capabilities: Copy + Debug + Default + Send + Sync + 'static = ();

    const MANAGED: &'static [&'static str] = &[];

    #[must_use]
    fn native_account(&self) -> Option<&str> { None }

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, provider: Provider, capabilities: Self::Capabilities) -> Comparison;

    #[must_use]
    fn removal(_: &Observation<Self>) -> SyncStatus { SyncStatus::OutOfSync }
}

impl<T: Resource> Observation<T> {
    #[must_use]
    pub fn in_scope(&self, provider: Provider, account: Option<&str>, scope: Option<&NativeScope>) -> bool {
        scope.is_none_or(|scope| scope.contains(provider, &self.location)) && account.zip(self.observed.native_account()).is_none_or(|(expected, supplied)| expected == supplied)
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone, Default)]
pub struct Cache(Arc<Mutex<BTreeMap<(TypeId, String), Arc<dyn Any + Send + Sync>>>>);

impl Cache {
    pub async fn get<T, E>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where T: Clone + Send + Sync + 'static {
        let slot = Arc::clone(self.0.lock().entry((TypeId::of::<T>(), key.to_owned())).or_insert_with(|| Arc::<OnceCell<T>>::default()));
        slot.downcast::<OnceCell<T>>().unwrap_or_default().get_or_try_init(|| load()).await.cloned()
    }
}

#[async_trait]
pub trait Scope: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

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
        futures::future::join_all(reports).await.into_iter().try_fold(Progress::Finished, |batch, report| report.map(|progress| batch.combine(progress)))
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
        Deadline::after(within).poll(|| self.status(operation).map(&observed), expired).await
    }
}

// --- [SUPPLIERS]

#[async_trait]
pub trait Supplier<T: Resource>: Scope {
    fn capabilities(&self) -> T::Capabilities { T::Capabilities::default() }

    fn list(&self) -> Discovery<'_, T>;

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { lookup.select(self.provider(), self.list()).await }

    async fn find_order(&self, _: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.find(Lookup::Owner(owner)).await }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, _: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(self.provider().uncreatable(owner)) }

    fn marks(&self) -> bool { true }

    async fn mark(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn apply(&self, found: &Observation<T>, _: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }
}

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn discover(&self) -> Discovery<'_, T> { self.list().try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).boxed() }

    #[must_use]
    pub fn compare(&self, found: &Observation<T>, change: &T::Change<'_>) -> Comparison { T::compare(found, change, self.provider(), self.capabilities()) }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { self.in_scope(lookup, self.find(lookup).await?) }

    pub async fn recover(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.in_scope(Lookup::Owner(owner), self.find_order(request, owner).await?) }

    fn in_scope(&self, lookup: Lookup<'_>, found: Option<Observation<T>>) -> Result<Option<Observation<T>>, ProviderError> {
        match (&found, lookup) {
            (Some(held), _) if !self.location().contains(self.provider(), &held.location) => Err(self.provider().refuse(lookup, "it is outside the selected region or zone")),
            (Some(held), Lookup::Owner(_)) if held.owner.is_none() && !self.marks() =>
                Err(self.provider().refuse(&held.identity.id, "it exists and may be the object ordered. The supplier records no owner. Confirm its identity and call adopt to take it")),
            (Some(held), Lookup::Owner(owner)) if !held.is_owned_by(owner) => Err(self.provider().refuse(lookup, Refusal::Foreign)),
            _ => Ok(found),
        }
    }

    pub async fn record(&self, found: &Observation<T>, owner: Option<Uuid>) -> Result<ObjectReference, ProviderError> {
        let account = match found.observed.native_account() {
            Some(account) => Some(account.to_owned()),
            None => self.account().await?,
        };
        Ok(ObjectReference { identity: found.identity.clone(), owner, account, scope: Some(self.native_scope(Some(&found.location))) })
    }

    pub async fn require(&self, held: &ObjectReference) -> Result<Observation<T>, ProviderError> {
        self.recorded(held).await?.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Absent))
    }

    #[must_use]
    pub fn owns(&self, found: &Observation<T>, owner: Option<Uuid>) -> bool { owner.is_none_or(|owner| self.adoption(found, owner, None) == SyncStatus::Synced) }

    #[must_use]
    pub fn adoption(&self, found: &Observation<T>, owner: Uuid, lost: Option<Uuid>) -> SyncStatus {
        let marks = self.marks();
        match Holder::of(found.owner.as_ref(), marks, |request| request == Some(owner)) {
            Holder::Another(previous) if marks && lost == Some(previous) => SyncStatus::OutOfSync,
            holder => holder.adoption(),
        }
    }

    pub async fn adopt(&self, held: &ObjectReference, lost: Option<Uuid>) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        self.adopt_observed(&held.identity.confirm(self.provider(), self.lookup(held).await?)?, owner, lost).await
    }

    pub async fn adopt_observed(&self, found: &Observation<T>, owner: Uuid, lost: Option<Uuid>) -> Result<Submission, ProviderError> {
        self.submit(found, self.adoption(found, owner, lost), self.mark(found, owner)).await
    }

    pub async fn marked(&self, held: &ObjectReference) -> Result<Option<Observation<T>>, ProviderError> {
        Ok(self.lookup(held).await?.filter(|found| self.marks() && found.is(self.provider(), &held.identity) && held.owner.is_some_and(|owner| found.is_owned_by(owner))))
    }

    pub async fn release(&self, held: &ObjectReference) -> Result<Submission, ProviderError> {
        match self.marked(held).await? {
            Some(found) => self.release_observed(&found).await,
            None => Ok(Submission::new(&held.identity.id, None)),
        }
    }

    pub async fn release_observed(&self, found: &Observation<T>) -> Result<Submission, ProviderError> { Ok(Submission::new(&found.identity.id, self.mark(found, Owner::NOBODY).await?)) }

    pub async fn change(&self, held: &ObjectReference, change: &T::Change<'_>, request: Uuid) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        let found = held.identity.confirm(self.provider(), self.lookup(held).await?)?;
        self.change_observed(&found, owner, change, request).await
    }

    pub async fn settle(&self, reference: &ObjectReference, change: &T::Change<'_>, request: Uuid, within: Duration) -> Result<Observation<T>, ProviderError> {
        self.owner(reference)?;
        let deadline = Deadline::after(within);
        let refuse = |reason| self.provider().refuse(&reference.identity.id, reason);
        let pending = || refuse(Refusal::State("the supplier has not confirmed the change"));
        let observe = |order: Option<Uuid>| {
            self.require(reference).map(move |result| {
                let current = match result {
                    Err(error) if error.retry_after().is_some() => return Ok(ControlFlow::Continue(Pending::from(error))),
                    result => result?,
                };
                match (self.compare(&current, change).status(), order) {
                    (SyncStatus::Synced, _) => Ok(ControlFlow::Break((current, None))),
                    (SyncStatus::OutOfSync, Some(id)) => Ok(ControlFlow::Break((current, Some(id)))),
                    (SyncStatus::Refused(reason), _) => Err(refuse(reason)),
                    (SyncStatus::Progressing, _) | (SyncStatus::OutOfSync, None) => Ok(ControlFlow::Continue(pending().into())),
                }
            })
        };
        let (current, order) = deadline.poll(|| observe(Some(request)), |last| last.unwrap_or_else(pending)).await?;
        let Some(id) = order else { return Ok(current) };
        let outcome = deadline.run(self.apply(&current, change, id)).await.ok_or_else(|| pending().unconfirmed())?;
        let uncertainty = match outcome {
            Ok(operation) => {
                self.finish(operation.as_ref(), "change the resource", deadline.left()).await.map_err(ProviderError::unconfirmed)?;
                None
            }
            Err(error) if error.is_rejected() || error.refusal().is_some() => return Err(error),
            Err(error) => Some(error),
        };
        deadline.poll(|| observe(None), |last| uncertainty.or(last).unwrap_or_else(pending)).await.map(|(confirmed, _)| confirmed).map_err(ProviderError::unconfirmed)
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

    pub fn owner(&self, held: &ObjectReference) -> Result<Uuid, ProviderError> { held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, "changing it needs its recorded owner")) }
}

// --- [KINDS]

#[async_trait]
pub trait Natives<Native: Send>: Scope {
    type Endpoint: Copy + Send + Sync + 'static;

    fn rows(&self, endpoint: Self::Endpoint, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Native, ProviderError>>;

    async fn fetch(&self, endpoint: Self::Endpoint, id: &str) -> Result<Option<Native>, ProviderError>;

    fn id(&self, _: Self::Endpoint, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn tag<T: Sync>(&self, _: Self::Endpoint, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn erase<T: Sync>(&self, endpoint: Self::Endpoint, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError>;
}

#[async_trait]
pub trait Kind<Account>: Resource
where Account: Natives<Self::Native>
{
    type Native: Send + 'static;

    const ENDPOINT: <Account as Natives<Self::Native>>::Endpoint;
    const REPLAY: Replay = Replay::Name;
    const MARKS: bool = true;

    #[must_use]
    fn capabilities() -> Self::Capabilities { Self::Capabilities::default() }

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> { account.rows(Self::ENDPOINT, lookup) }

    async fn fetch(account: &Account, id: &str) -> Result<Option<Self::Native>, ProviderError> { account.fetch(Self::ENDPOINT, id).await }

    async fn observe(account: &Account, native: Self::Native) -> Result<Observation<Self>, ProviderError>;

    fn discover<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> { observed(Self::rows(account, lookup), |native| Self::observe(account, native)) }

    fn id(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { account.id(Self::ENDPOINT, owner) }

    async fn find_order(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let id = Self::id(account, request, owner)?;
        account.find(id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id)).await
    }

    async fn create(account: &Account, _: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(account.provider().uncreatable(owner)) }

    async fn mark(account: &Account, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { account.tag(Self::ENDPOINT, found, owner).await }

    async fn apply(account: &Account, found: &Observation<Self>, _: &Self::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(account.provider().unchangeable(&found.identity.id)) }

    async fn check_removal(_: &Account, _: &Observation<Self>) -> Result<(), ProviderError> { Ok(()) }

    async fn delete(account: &Account, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> { account.erase(Self::ENDPOINT, found, request).await }
}

#[async_trait]
impl<Account, T> Supplier<T> for Account
where
    Account: Natives<T::Native>,
    T: Kind<Account>,
{
    fn capabilities(&self) -> T::Capabilities { T::capabilities() }

    fn list(&self) -> Discovery<'_, T> { T::discover(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => OptionFuture::from(T::fetch(self, id).await?.map(|native| T::observe(self, native))).await.transpose(),
            Lookup::Owner(_) => lookup.select(self.provider(), T::discover(self, Some(lookup))).await,
        }
    }

    async fn find_order(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { T::find_order(self, request, owner).await }

    fn replay(&self) -> Replay { T::REPLAY }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    fn marks(&self) -> bool { T::MARKS }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { T::mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> { T::apply(self, found, change, request).await }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        T::check_removal(self, found).await?;
        T::delete(self, found, request).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn observed<'scope, Native: Send + 'scope, T: Send + 'scope, Read>(
    rows: BoxStream<'scope, Result<Native, ProviderError>>,
    observe: impl Fn(Native) -> Read + Send + 'scope,
) -> Discovery<'scope, T>
where
    Read: Future<Output = Result<Observation<T>, ProviderError>> + Send + 'scope,
{
    let reads = rows.map(move |native| {
        let read = native.map(&observe);
        async move { read?.await }
    });
    reads.buffered(CONCURRENT_READS).boxed()
}

pub fn observed_with<'scope, Native, Shared, Load, T, Read>(
    rows: BoxStream<'scope, Result<Native, ProviderError>>,
    load: impl FnOnce(&[Result<Native, ProviderError>]) -> Load + Send + 'scope,
    observe: impl Fn(Native, Option<Arc<Shared>>) -> Read + Send + 'scope,
) -> Discovery<'scope, T>
where
    Native: Send + 'scope,
    Shared: Send + Sync + 'scope,
    Load: Future<Output = Result<Shared, ProviderError>> + Send + 'scope,
    T: Send + 'scope,
    Read: Future<Output = Result<Observation<T>, ProviderError>> + Send + 'scope,
{
    let listing = async move {
        let rows = rows.collect::<Vec<_>>().await;
        let data = rows.iter().flatten().next().map(|_| load(&rows));
        let (shared, failure) = match OptionFuture::from(data).await.transpose() {
            Ok(data) => (data.map(Arc::new), None),
            Err(error) => (None, Some(Err(error))),
        };
        observed(stream::iter(rows).boxed(), move |native| observe(native, shared.clone())).chain(stream::iter(failure))
    };
    stream::once(listing).flatten().boxed()
}
