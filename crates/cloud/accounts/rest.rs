use core::future::ready;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::provider::{Operation, Progress, Replay, Submission};
use crate::resource::{Discovery, Lookup, Observation};
use crate::supplier::{Resource, Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Rest: Scope {
    type Endpoint: Copy + Send + Sync + 'static;
    type Native: Send + 'static;

    fn rows(&self, endpoint: Self::Endpoint) -> BoxStream<'_, Result<(String, Self::Native), ProviderError>>;

    fn id(&self, _: Self::Endpoint, _: Uuid) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn fetch(&self, endpoint: Self::Endpoint, id: &str) -> Result<Option<Self::Native>, ProviderError>;

    async fn tag(&self, _: Self::Endpoint, id: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unmarkable(id)) }

    async fn erase(&self, endpoint: Self::Endpoint, id: &str, revision: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn progress(&self, operation: &Operation) -> Result<Progress, ProviderError>;
}

#[async_trait]
pub trait Kind<Account: Rest>: Resource {
    const ENDPOINT: Account::Endpoint;
    const REPLAY: Replay = Replay::Name;
    const MARKS: bool = true;

    fn rows(account: &Account) -> BoxStream<'_, Result<(String, Account::Native), ProviderError>> { account.rows(Self::ENDPOINT) }

    fn id(account: &Account, owner: Uuid) -> Result<Option<String>, ProviderError> { account.id(Self::ENDPOINT, owner) }

    async fn observe(account: &Account, id: String, native: Account::Native) -> Result<Option<Observation<Self>>, ProviderError>;

    async fn recover(account: &Account, _: &Self::Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { account.find(Lookup::Owner(owner)).await }

    async fn create(account: &Account, _: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(account.provider().uncreatable(owner)) }

    async fn mark(account: &Account, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { account.tag(Self::ENDPOINT, &found.identity.id, owner).await }

    async fn apply(account: &Account, found: &Observation<Self>, _: &Self::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(account.provider().unchangeable(&found.identity.id)) }

    async fn delete(account: &Account, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        account.erase(Self::ENDPOINT, &found.identity.id, found.revision.as_deref(), request).await
    }
}

#[async_trait]
impl<Account: Rest, T: Kind<Account>> Supplier<T> for Account {
    fn list(&self) -> Discovery<'_, T> {
        let observed = T::rows(self).map_ok(|(id, native)| T::observe(self, id, native)).try_buffered(CONCURRENT_READS);
        observed.try_filter_map(|found| ready(Ok(found))).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        let id = match lookup {
            Lookup::Id(id) => Some(id.to_owned()),
            Lookup::Owner(owner) => T::id(self, owner)?,
        };
        let Some(id) = id else { return lookup.select(self.provider(), self.list()).await };
        let Some(native) = self.fetch(T::ENDPOINT, &id).await? else { return Ok(None) };
        T::observe(self, id, native).await?.map(Some).ok_or_else(|| self.provider().refuse(lookup, Refusal::Unsupported("it is of another kind")))
    }

    async fn recover(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { T::recover(self, request, owner).await }

    fn replay(&self) -> Replay { T::REPLAY }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    fn marks(&self) -> bool { T::MARKS }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { T::mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> { T::apply(self, found, change, request).await }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> { T::delete(self, found, request).await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.progress(operation).await }
}
