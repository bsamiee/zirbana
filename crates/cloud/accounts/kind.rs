use async_trait::async_trait;
use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::BoxStream;
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::provider::{Operation, Replay, Submission};
use crate::resource::{Discovery, Lookup, Observation};
use crate::supplier::{Resource, Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

pub const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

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

    fn id(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { account.id(Self::ENDPOINT, owner) }

    async fn recover(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        match Self::id(account, request, owner)? {
            Some(id) => account.find(Lookup::Id(&id)).await,
            None => account.find(Lookup::Owner(owner)).await,
        }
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
    fn list(&self) -> Discovery<'_, T> { observed(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => OptionFuture::from(T::fetch(self, id).await?.map(|native| T::observe(self, native))).await.transpose(),
            Lookup::Owner(_) => lookup.select(self.provider(), observed(self, Some(lookup))).await,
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
        T::delete(self, found, request).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn observed<'scope, Account, T>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, T>
where
    Account: Natives<T::Native>,
    T: Kind<Account>,
{
    T::rows(account, lookup).map(async |native| T::observe(account, native?).await).buffered(CONCURRENT_READS).boxed()
}
