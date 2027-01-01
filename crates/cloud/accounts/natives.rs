use core::future::ready;
use core::{iter, slice};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::operations::Operation;
use crate::orders::{Guarantees, Submission};
use crate::resource::{Discovery, Lookup, Observation, Owner, Resource};
use crate::supplier::{Scope, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Endpoint: Copy + Send + Sync + 'static {
    const ONLY: Option<Self> = None;
}

pub trait Natives<Native: Send>: Scope {
    type Endpoint: Endpoint = ();
    type Order: Send = !;

    fn guarantees(_: Self::Endpoint) -> Guarantees { Guarantees { .. } }
    fn rows(&self, endpoint: Self::Endpoint, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Native, ProviderError>>;
    fn fetch(&self, endpoint: Self::Endpoint, id: &str) -> impl Future<Output = Result<Option<Native>, ProviderError>> + Send;
    fn id(&self, _: Self::Endpoint, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    fn submit(&self, _: Self::Endpoint, _: Option<String>, owner: Uuid, _: Self::Order) -> impl Future<Output = Result<Submission, ProviderError>> + Send {
        ready(Err(self.provider().uncreatable(owner)))
    }

    fn tag<T: Sync>(&self, _: Self::Endpoint, found: &Observation<T>, _: Uuid) -> impl Future<Output = Result<Operation, ProviderError>> + Send {
        ready(Err(self.provider().unmarkable(&found.identity.id)))
    }

    fn erase<T: Sync>(&self, endpoint: Self::Endpoint, found: &Observation<T>, request: Uuid) -> impl Future<Output = Result<Operation, ProviderError>> + Send;
}

pub trait Kind<Account>: Resource
where Account: Natives<Self::Native>
{
    type Native: Clone + Send + Sync + 'static;
    type Related: Default + Send + Sync = ();

    const ENDPOINT: <Account as Natives<Self::Native>>::Endpoint = <Account as Natives<Self::Native>>::Endpoint::ONLY.expect("each kind of this account states its endpoint");

    fn guarantees() -> Guarantees { <Account as Natives<Self::Native>>::guarantees(Self::ENDPOINT) }
    fn capabilities() -> Self::Capabilities { Self::Capabilities::default() }

    // --- [OBSERVATION]

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> { account.rows(Self::ENDPOINT, lookup) }
    fn fetch(account: &Account, id: &str) -> impl Future<Output = Result<Option<Self::Native>, ProviderError>> + Send { account.fetch(Self::ENDPOINT, id) }
    fn complete(_: &Account, native: Self::Native) -> impl Future<Output = Result<Self::Native, ProviderError>> + Send { ready(Ok(native)) }
    fn related(_: &Account, _: &[Self::Native]) -> impl Future<Output = Result<Self::Related, ProviderError>> + Send { ready(Ok(Self::Related::default())) }
    fn observe(account: &Account, native: Self::Native, related: &Self::Related) -> Result<Observation<Self>, ProviderError>;

    fn current(account: &Account, found: &Observation<Self>) -> impl Future<Output = Result<Self::Native, ProviderError>> + Send {
        async move {
            let native = Self::fetch(account, &found.identity.id).await?.ok_or_else(|| account.provider().refuse(&found.identity.id, Refusal::Absent))?;
            found.confirm(account.provider(), Some(Self::observe(account, native.clone(), &Self::Related::default())?)).map(|_| native)
        }
    }

    // --- [ORDERS]

    fn order(_: &Account, _: &Self::Request<'_>, _: Uuid) -> Result<Option<<Account as Natives<Self::Native>>::Order>, ProviderError> { Ok(None) }

    fn check(account: &Account, request: &Self::Request<'_>) -> Result<(), ProviderError> { Self::order(account, request, Owner::NOBODY).and(Self::id(account, request, Owner::NOBODY)).map(drop) }

    fn id(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        Self::name(request).map_or_else(|| account.id(Self::ENDPOINT, owner), |name| Ok(Some(name.to_owned())))
    }

    fn find_order(account: &Account, request: &Self::Request<'_>, owner: Uuid) -> impl Future<Output = Result<Option<Observation<Self>>, ProviderError>> + Send {
        async move {
            let id = Self::id(account, request, owner)?;
            account.find(id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id)).await
        }
    }

    fn create(account: &Account, request: Self::Request<'_>, owner: Uuid) -> impl Future<Output = Result<Submission, ProviderError>> + Send {
        async move {
            let order = Self::order(account, &request, owner)?.ok_or_else(|| account.provider().uncreatable(owner))?;
            account.submit(Self::ENDPOINT, Self::id(account, &request, owner)?, owner, order).await
        }
    }

    // --- [CHANGES]

    fn mark(account: &Account, found: &Observation<Self>, owner: Uuid) -> impl Future<Output = Result<Operation, ProviderError>> + Send { account.tag(Self::ENDPOINT, found, owner) }

    fn apply(account: &Account, found: &Observation<Self>, _: &Self::Change<'_>, _: Uuid) -> impl Future<Output = Result<Operation, ProviderError>> + Send {
        ready(Err(account.provider().unchangeable(&found.identity.id)))
    }

    fn check_removal(_: &Account, _: &Observation<Self>) -> impl Future<Output = Result<(), ProviderError>> + Send { ready(Ok(())) }
    fn delete(account: &Account, found: &Observation<Self>, request: Uuid) -> impl Future<Output = Result<Operation, ProviderError>> + Send { account.erase(Self::ENDPOINT, found, request) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Endpoint for () {
    const ONLY: Option<Self> = Some(());
}

impl Endpoint for &'static str {}

#[async_trait]
impl<Account, T> Supplier<T> for Account
where
    Account: Natives<T::Native>,
    T: Kind<Account>,
{
    fn guarantees(&self) -> Guarantees { T::guarantees() }
    fn capabilities(&self) -> T::Capabilities { T::capabilities() }
    fn list(&self) -> Discovery<'_, T> { discovery(self, None) }
    fn list_owned(&self, owner: Uuid) -> Discovery<'_, T> { discovery(self, Some(Lookup::Owner(owner))) }

    async fn find_by_id(&self, id: &str) -> Result<Option<Observation<T>>, ProviderError> {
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
