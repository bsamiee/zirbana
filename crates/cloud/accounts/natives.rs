use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, future::OptionFuture, stream, stream::BoxStream};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::operations::Operation;
use crate::orders::{Guarantees, Submission};
use crate::polling::Limits;
use crate::resource::{Discovery, Lookup, Observation, Ownership, Resource};
use crate::supplier::{Scope, Supplier};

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
    const GUARANTEES: Guarantees;

    #[must_use]
    fn capabilities() -> Self::Capabilities { Self::Capabilities::default() }

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> { account.rows(Self::ENDPOINT, lookup) }

    async fn fetch(account: &Account, id: &str) -> Result<Option<Self::Native>, ProviderError> { account.fetch(Self::ENDPOINT, id).await }

    async fn observe(account: &Account, native: Self::Native) -> Result<Observation<Self>, ProviderError>;

    fn discover<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed(account.limits(), Self::rows(account, lookup), |native| Self::observe(account, native))
    }

    fn id(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { account.id(Self::ENDPOINT, owner) }

    async fn find_order(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        match (Self::id(account, request, owner)?.as_deref(), Self::GUARANTEES.ownership) {
            (Some(id), _) => account.find(Lookup::Id(id)).await,
            (None, Ownership::Writable | Ownership::ReadOnly) => account.find(Lookup::Owner(owner)).await,
            (None, Ownership::Unrecorded) => Ok(None),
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
    fn guarantees(&self) -> Guarantees { T::GUARANTEES }

    fn capabilities(&self) -> T::Capabilities { T::capabilities() }

    fn list(&self) -> Discovery<'_, T> { T::discover(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => OptionFuture::from(T::fetch(self, id).await?.map(|native| T::observe(self, native))).await.transpose(),
            Lookup::Owner(_) => lookup.select(self.provider(), T::discover(self, Some(lookup))).await,
        }
    }

    async fn find_order(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { T::find_order(self, request, owner).await }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { T::mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> { T::apply(self, found, change, request).await }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        T::check_removal(self, found).await?;
        T::delete(self, found, request).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn observed<'scope, Native: Send + 'scope, T: Send + 'scope, Read>(
    limits: Limits,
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
    reads.buffered(limits.concurrency.get()).boxed()
}

pub fn observed_with<'scope, Native, Shared, Load, T, Read>(
    limits: Limits,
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
        observed(limits, stream::iter(rows).boxed(), move |native| observe(native, shared.clone())).chain(stream::iter(failure))
    };
    stream::once(listing).flatten().boxed()
}
