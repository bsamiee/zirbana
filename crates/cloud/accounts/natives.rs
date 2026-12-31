use core::{iter, slice};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::operations::Operation;
use crate::orders::{Guarantees, Submission};
use crate::resource::{Discovery, Lookup, Observation, Ownership, Resource};
use crate::supplier::{Scope, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Natives<Native: Send>: Scope {
    type Endpoint: Copy + Send + Sync + 'static;

    fn rows(&self, endpoint: Self::Endpoint, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Native, ProviderError>>;

    async fn fetch(&self, endpoint: Self::Endpoint, id: &str) -> Result<Option<Native>, ProviderError>;

    fn id(&self, _: Self::Endpoint, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn tag<T: Sync>(&self, _: Self::Endpoint, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn erase<T: Sync>(&self, endpoint: Self::Endpoint, found: &Observation<T>, request: Uuid) -> Result<Operation, ProviderError>;
}

#[async_trait]
pub trait Kind<Account>: Resource
where Account: Natives<Self::Native>
{
    type Native: Clone + Send + Sync + 'static;
    type Related: Default + Send + Sync = ();

    const ENDPOINT: <Account as Natives<Self::Native>>::Endpoint;
    const GUARANTEES: Guarantees;

    fn capabilities() -> Self::Capabilities { Self::Capabilities::default() }

    // --- [OBSERVATION]

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> { account.rows(Self::ENDPOINT, lookup) }

    async fn fetch(account: &Account, id: &str) -> Result<Option<Self::Native>, ProviderError> { account.fetch(Self::ENDPOINT, id).await }

    async fn complete(_: &Account, native: Self::Native) -> Result<Self::Native, ProviderError> { Ok(native) }

    async fn related(_: &Account, _: &[Self::Native]) -> Result<Self::Related, ProviderError> { Ok(Self::Related::default()) }

    fn observe(account: &Account, native: Self::Native, related: &Self::Related) -> Result<Observation<Self>, ProviderError>;

    async fn current(account: &Account, found: &Observation<Self>) -> Result<Self::Native, ProviderError> {
        let native = Self::fetch(account, &found.identity.id).await?.ok_or_else(|| account.provider().refuse(&found.identity.id, Refusal::Absent))?;
        found.confirm(account.provider(), Some(Self::observe(account, native.clone(), &Self::Related::default())?)).map(|_| native)
    }

    // --- [ORDERS]

    fn check(_: &Account, _: &Self::Request<'_>) -> Result<(), ProviderError> { Ok(()) }

    fn id(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { account.id(Self::ENDPOINT, owner) }

    async fn find_order(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        match (Self::id(account, request, owner)?.as_deref(), Self::GUARANTEES.ownership) {
            (Some(id), _) => account.find(Lookup::Id(id)).await,
            (None, Ownership::Writable | Ownership::ReadOnly) => account.find(Lookup::Owner(owner)).await,
            (None, Ownership::Unrecorded) => Ok(None),
        }
    }

    async fn create(account: &Account, _: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(account.provider().uncreatable(owner)) }

    // --- [CHANGES]

    async fn mark(account: &Account, found: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> { account.tag(Self::ENDPOINT, found, owner).await }

    async fn apply(account: &Account, found: &Observation<Self>, _: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> { Err(account.provider().unchangeable(&found.identity.id)) }

    async fn check_removal(_: &Account, _: &Observation<Self>) -> Result<(), ProviderError> { Ok(()) }

    async fn delete(account: &Account, found: &Observation<Self>, request: Uuid) -> Result<Operation, ProviderError> { account.erase(Self::ENDPOINT, found, request).await }
}

#[async_trait]
impl<Account, T> Supplier<T> for Account
where
    Account: Natives<T::Native>,
    T: Kind<Account>,
{
    fn guarantees(&self) -> Guarantees { T::GUARANTEES }

    fn capabilities(&self) -> T::Capabilities { T::capabilities() }

    fn list(&self) -> Discovery<'_, T> { discovery(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return lookup.select(self.provider(), discovery(self, Some(lookup))).await };
        let Some(native) = T::fetch(self, id).await? else { return Ok(None) };
        let native = T::complete(self, native).await?;
        let related = T::related(self, slice::from_ref(&native)).await?;
        T::observe(self, native, &related).map(Some)
    }

    fn check(&self, request: &T::Request<'_>) -> Result<(), ProviderError> { T::check(self, request) }

    async fn find_order(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { T::find_order(self, request, owner).await }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> { T::mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, request: Uuid) -> Result<Operation, ProviderError> { T::apply(self, found, change, request).await }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Operation, ProviderError> {
        T::check_removal(self, found).await?;
        T::delete(self, found, request).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn discovery<'scope, Account, T>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, T>
where
    Account: Natives<T::Native>,
    T: Kind<Account>,
{
    let completed = T::rows(account, lookup).map_ok(move |native| T::complete(account, native)).try_buffered(account.limits().concurrency.get());
    let observed = async move {
        let (natives, unread): (Vec<_>, Vec<_>) = completed.collect::<Vec<_>>().await.into_iter().partition_result();
        let related = if natives.is_empty() { Ok(T::Related::default()) } else { T::related(account, &natives).await };
        let (related, unrelated) = related.map_or_else(|error| (T::Related::default(), Some(error)), |related| (related, None));
        let found = natives.into_iter().map(|native| T::observe(account, native, &related)).collect::<Vec<_>>();
        stream::iter(iter::chain(found, unread.into_iter().chain(unrelated).map(Err)))
    };
    stream::once(observed).flatten().boxed()
}
