use core::future::ready;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::{StreamExt, TryStreamExt, stream};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Client, PROVIDER, Resource, Revision, identified_url, resource_url};
use crate::errors::{ProviderError, Refusal};
use crate::http::stated;
use crate::provider::{Operation, Progress, Provider, Replay, Submission};
use crate::resource::{Discovery, Location, Lookup, Observation, Owner};
use crate::supplier::{self, Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct ResourceType {
    pub namespace: &'static str,
    pub name: &'static str,
    pub version: &'static str,
}

#[derive(Debug, Clone)]
pub struct Subscription {
    pub client: Client,
    pub id: String,
    pub group: Option<String>,
    pub location: Location,
}

impl Subscription {
    pub fn url(&self, kind: ResourceType, id: &str) -> Result<Url, ProviderError> { identified_url(&self.id, id, kind.namespace, kind.name, kind.version) }

    pub fn region(&self) -> Result<&str, ProviderError> { self.location.region.as_deref().ok_or_else(|| PROVIDER.refuse("an Azure resource", "creating it needs a region")) }

    #[must_use]
    pub fn zones(&self) -> Option<[&str; 1]> { self.location.zone.as_deref().map(|zone| [zone]) }

    pub async fn native<P>(&self, kind: ResourceType, id: &str, expand: Option<&str>) -> Result<Option<Resource<P>>, ProviderError>
    where P: DeserializeOwned {
        let mut url = self.url(kind, id)?;
        url.query_pairs_mut().extend_pairs(expand.map(|part| ("$expand", part)));
        Ok(self.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    pub async fn put<T: Collection>(&self, name: &str, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let url = self.named_url(T::TYPE, name)?;
        let operation = self.client.change("create the Azure resource", Method::Put, &url, Some(Revision::New), owner, Some(&stated(body))).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn patch<T: Collection>(&self, found: &Observation<T>, request: Uuid, body: Value) -> Result<Option<Operation>, ProviderError> {
        self.change(found, Method::Patch, request, Some(stated(body))).await
    }

    async fn change<T: Collection>(&self, found: &Observation<T>, method: Method, request: Uuid, body: Option<Value>) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(T::TYPE, &found.identity.id)?;
        self.client.change("change the Azure resource", method, &url, found.revision.as_deref().map(Revision::Match), request, body.as_ref()).await
    }

    fn named_url(&self, kind: ResourceType, name: &str) -> Result<Url, ProviderError> {
        let group = self.group.as_deref().ok_or_else(|| PROVIDER.refuse(name, "naming it needs a resource group"))?;
        resource_url(&self.id, &["resourceGroups", group, "providers", kind.namespace, kind.name, name], kind.version)
    }
}

#[async_trait]
impl Scope for Subscription {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

impl Resource<Value> {
    pub fn decode<P: DeserializeOwned>(&self) -> Result<P, ProviderError> { PROVIDER.decode(self.properties.as_ref().ok_or_else(|| self.incomplete())?) }

    pub fn observe<T>(self, immutable: Option<String>, state: Option<&PollerStatus>, observed: T) -> Result<Observation<T>, ProviderError> {
        let (id, immutable) = self.id.clone().zip(immutable).ok_or_else(|| self.incomplete())?;
        let owner = self.tag(Owner::KEY).map(|mark| mark.to_owned().into());
        let failure = matches!(state, Some(PollerStatus::Failed | PollerStatus::Canceled)).then(|| format!("its provisioning ended as {state:?}"));
        let location = Location { region: self.location, zone: self.zones.into_iter().flatten().next() };
        Ok(Observation { name: self.name, location, revision: self.etag, failure, ..Observation::new(id, immutable, owner, state == Some(&PollerStatus::Succeeded), observed) })
    }

    #[must_use]
    pub fn incomplete(&self) -> ProviderError { ProviderError::incomplete(PROVIDER, self.id.as_deref().or(self.name.as_deref()).unwrap_or("an Azure resource")) }
}

#[async_trait]
pub trait Collection: supplier::Resource {
    const TYPE: ResourceType;
    const EXPAND: Option<&'static str> = None;
    const IS_NAMED_BY_OWNER: bool = true;

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError>;

    async fn create(subscription: &Subscription, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn apply(_: &Subscription, found: &Observation<Self>, _: &Self::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("Azure has no change for it")))
    }

    async fn check_removal(_: &Subscription, _: &Observation<Self>) -> Result<(), ProviderError> { Ok(()) }
}

#[async_trait]
impl<T: Collection> Supplier<T> for Subscription {
    fn list(&self) -> Discovery<'_, T> {
        let first = resource_url(&self.id, &["providers", T::TYPE.namespace, T::TYPE.name], T::TYPE.version);
        let observe = async move |native: Resource<Value>| match &native.id {
            Some(id) if T::EXPAND.is_some() => self.find(Lookup::Id(id)).await,
            _ => T::observe(self, native).await.map(Some),
        };
        let rows = stream::iter([first]).map_ok(|first| self.client.list(first)).try_flatten();
        rows.map_ok(observe).try_buffered(CONCURRENT_READS).try_filter_map(|found| ready(Ok(found))).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        let native = match lookup {
            Lookup::Owner(_) if !T::IS_NAMED_BY_OWNER => return lookup.select(PROVIDER, self.list()).await,
            Lookup::Owner(_) => self.native(T::TYPE, self.named_url(T::TYPE, &lookup.name("resource"))?.path(), T::EXPAND).await?,
            Lookup::Id(id) => self.native(T::TYPE, id, T::EXPAND).await?,
        };
        match native {
            Some(native) => T::observe(self, native).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&self.url(T::TYPE, &found.identity.id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> { T::apply(self, found, change, request).await }

    async fn delete(&self, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        T::check_removal(self, found).await?;
        self.change(found, Method::Delete, request, None).await
    }
}
