use core::any::{Any, TypeId};
use core::{fmt::Debug, future::ready};
use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream::BoxStream};
use serde::Serialize;
use tokio::{sync::OnceCell, time::sleep};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal, present};
use crate::provider::{Operation, PollingBackoff, Progress, Provider, Replay, Submission};
use crate::resource::{Discovery, Location, Lookup, NativeScope, Observation, Owner, Recorded};
use crate::survey::Records;

// --- [VALUES] --------------------------------------------------------------------------

pub const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Standing {
    #[display("stands as declared")]
    Settled,
    #[display("is changing")]
    Underway,
    #[display("changes")]
    Differs,
    #[display("conflicts: {_0}")]
    Refused(Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixed(!);

impl From<Fixed> for &'static str {
    fn from(change: Fixed) -> Self { match change.0 {} }
}

pub trait Resource: Debug + Send + Sync + Sized + 'static {
    type Request<'input>: Send + Sync;
    type Change<'input>: Debug + Send + Sync;

    const MANAGED: &'static [&'static str] = &[];

    #[must_use]
    fn native_account(&self) -> Option<&str> { None }

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, provider: Provider) -> Standing;

    #[must_use]
    fn removal(_: &Observation<Self>) -> Standing { Standing::Differs }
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
    pub async fn get<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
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

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Err(self.provider().refuse(operation, "the provider names no operation. Read the resource until it settles")) }

    async fn finish(&self, operation: &Operation, action: &'static str) -> Result<(), ProviderError> {
        let mut backoff = PollingBackoff::default();
        loop {
            match self.status(operation).await.map_err(ProviderError::unconfirmed)? {
                Progress::Pending { after } => sleep(backoff.after(after)).await,
                Progress::Failed { reason } => break Err(ProviderError::sdk(self.provider(), action)(reason)),
                Progress::Finished | Progress::Expired | Progress::Awaiting(_) | Progress::Ending { .. } => break Ok(()),
            }
        }
    }
}

// --- [SUPPLIERS]

#[async_trait]
pub trait Supplier<T: Resource>: Scope {
    fn list(&self) -> Discovery<'_, T>;

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { lookup.select(self.provider(), self.list()).await }

    async fn recover(&self, _: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.find(Lookup::Owner(owner)).await }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, _: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(self.provider().uncreatable(owner)) }

    fn marks(&self) -> bool { true }

    async fn mark(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn apply(&self, found: &Observation<T>, _: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }
}

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn discover(&self) -> Discovery<'_, T> { self.list().try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).map_ok(Observation::without_released_mark).boxed() }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { self.in_scope(lookup, self.find(lookup).await?) }

    pub async fn made(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.in_scope(Lookup::Owner(owner), self.recover(request, owner).await?) }

    fn in_scope(&self, lookup: Lookup<'_>, found: Option<Observation<T>>) -> Result<Option<Observation<T>>, ProviderError> {
        match (&found, lookup) {
            (Some(held), Lookup::Owner(owner)) if !held.is_owned_by(owner) => Err(self.provider().refuse(lookup, Refusal::Foreign)),
            (Some(held), _) if !self.location().contains(self.provider(), &held.location) => Err(self.provider().refuse(lookup, "it is outside the selected region or zone")),
            _ => Ok(found.map(Observation::without_released_mark)),
        }
    }

    pub async fn record(&self, found: &Observation<T>, owner: Option<Uuid>) -> Result<Recorded, ProviderError> {
        let account = match found.observed.native_account() {
            Some(account) => Some(account.to_owned()),
            None => self.account().await?,
        };
        Ok(Recorded { identity: found.identity.clone(), owner, account, scope: Some(self.native_scope(Some(&found.location))) })
    }

    pub async fn require(&self, held: &Recorded) -> Result<Observation<T>, ProviderError> { self.recorded(held).await?.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Absent)) }

    #[must_use]
    pub fn owns(&self, found: &Observation<T>, owner: Option<Uuid>) -> bool { owner.is_none_or(|owner| found.is_owned_by(owner) || found.owner.is_none() && !self.marks()) }

    pub async fn adopt(&self, held: &Recorded, lost: Option<Uuid>) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        let found = self.require(&Recorded { owner: None, ..held.clone() }).await?;
        let standing = match lost {
            Some(lost) if found.is_owned_by(lost) => Standing::Differs,
            _ => self.holder(&found, &Records { requests: [owner].into(), ..Records::default() }, held.account.as_deref()).adoption(),
        };
        self.submit(held, standing, self.mark(&found, owner)).await
    }

    pub async fn marked(&self, held: &Recorded) -> Result<Option<Observation<T>>, ProviderError> {
        Ok(self.lookup(held).await?.filter(|found| self.marks() && found.is(self.provider(), &held.identity) && held.owner.is_some_and(|owner| found.is_owned_by(owner))))
    }

    pub async fn release(&self, held: &Recorded) -> Result<Submission, ProviderError> {
        let found = self.marked(held).await?;
        let operation = OptionFuture::from(found.as_ref().map(|found| self.mark(found, Owner::NOBODY))).await.transpose()?.flatten();
        Ok(Submission::new(&held.identity.id, operation))
    }

    pub async fn change(&self, held: &Recorded, change: &T::Change<'_>, request: Uuid) -> Result<Submission, ProviderError> {
        self.owner(held)?;
        let found = self.require(held).await?;
        self.submit(held, T::compare(&found, change, self.provider()), self.apply(&found, change, request)).await
    }

    pub async fn remove(&self, held: &Recorded, request: Uuid) -> Result<Submission, ProviderError> {
        self.owner(held)?;
        match self.recorded(held).await? {
            Some(found) => self.submit(held, T::removal(&found), self.delete(&found, request)).await,
            None => Ok(Submission::new(&held.identity.id, None)),
        }
    }

    async fn submit(&self, held: &Recorded, standing: Standing, send: impl Future<Output = Result<Option<Operation>, ProviderError>> + Send) -> Result<Submission, ProviderError> {
        let operation = match standing {
            Standing::Settled | Standing::Underway => None,
            Standing::Differs => send.await?,
            Standing::Refused(refusal) => return Err(self.provider().refuse(&held.identity.id, refusal)),
        };
        Ok(Submission::new(&held.identity.id, operation))
    }

    async fn lookup(&self, held: &Recorded) -> Result<Option<Observation<T>>, ProviderError> {
        self.verify_scope(&held.identity.id, held.account.as_deref(), held.scope.as_ref()).await?;
        let found = self.read(Lookup::Id(&held.identity.id)).await?;
        let matches = found.as_ref().is_none_or(|found| found.in_scope(self.provider(), held.account.as_deref(), held.scope.as_ref()));
        matches.then_some(found).ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Replaced))
    }

    pub async fn recorded(&self, held: &Recorded) -> Result<Option<Observation<T>>, ProviderError> {
        match self.lookup(held).await? {
            Some(found) if !found.is(self.provider(), &held.identity) => Err(self.provider().refuse(&held.identity.id, Refusal::Replaced)),
            Some(found) if !self.owns(&found, held.owner) => Err(self.provider().refuse(&held.identity.id, Refusal::Foreign)),
            found => Ok(found),
        }
    }

    fn owner(&self, held: &Recorded) -> Result<Uuid, ProviderError> { held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, "changing it needs its recorded owner")) }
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

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> { account.rows(Self::ENDPOINT, lookup) }

    async fn fetch(account: &Account, id: &str) -> Result<Option<Self::Native>, ProviderError> { account.fetch(Self::ENDPOINT, id).await }

    async fn observe(account: &Account, native: Self::Native) -> Result<Observation<Self>, ProviderError>;

    fn discover<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> { observed(Self::rows(account, lookup), |native| Self::observe(account, native)) }

    fn id(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { account.id(Self::ENDPOINT, owner) }

    async fn recover(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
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
    fn list(&self) -> Discovery<'_, T> { T::discover(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => OptionFuture::from(T::fetch(self, id).await?.map(|native| T::observe(self, native))).await.transpose(),
            Lookup::Owner(_) => lookup.select(self.provider(), T::discover(self, Some(lookup))).await,
        }
    }

    async fn recover(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { T::recover(self, request, owner).await }

    fn replay(&self) -> Replay { T::REPLAY }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    fn marks(&self) -> bool { T::MARKS }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { T::mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> { T::apply(self, found, change, request).await }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        T::check_removal(self, found).await?;
        Ok(present(T::delete(self, found, request).await)?.flatten())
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
