use core::future::ready;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Client, PROVIDER, Resource, Revision, identified_url, resource_url};
use crate::errors::ProviderError;
use crate::http::stated;
use crate::provider::{Operation, Progress, Provider, Submission};
use crate::resource::{Location, Lookup, Observation, Owner};
use crate::rest::{Collection, Rest};
use crate::supplier::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct ResourceType {
    pub namespace: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub expand: Option<&'static str>,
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

    pub async fn native<P>(&self, kind: ResourceType, id: &str) -> Result<Option<Resource<P>>, ProviderError>
    where P: DeserializeOwned {
        let mut url = self.url(kind, id)?;
        url.query_pairs_mut().extend_pairs(kind.expand.map(|part| ("$expand", part)));
        Ok(self.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    async fn expanded(&self, kind: ResourceType, native: Resource<Value>) -> Result<Option<Resource<Value>>, ProviderError> {
        match &native.id {
            Some(id) if kind.expand.is_some() => self.native(kind, id).await,
            _ => Ok(Some(native)),
        }
    }

    pub async fn put<T: Collection<Self>>(&self, name: &str, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let url = self.named_url(T::ENDPOINT, name)?;
        let operation = self.client.change("create the Azure resource", Method::Put, &url, Some(Revision::New), owner, Some(&stated(body))).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn patch<T: Collection<Self>>(&self, found: &Observation<T>, request: Uuid, body: Value) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(T::ENDPOINT, &found.identity.id)?;
        self.client.change("change the Azure resource", Method::Patch, &url, found.revision.as_deref().map(Revision::Match), request, Some(&stated(body))).await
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

    pub fn observe<T>(self, immutable: Option<String>, state: Option<&PollerStatus>, observed: T) -> Result<Option<Observation<T>>, ProviderError> {
        let (id, immutable) = self.id.clone().zip(immutable).ok_or_else(|| self.incomplete())?;
        let owner = self.tag(Owner::KEY).map(|mark| mark.to_owned().into());
        let failure = matches!(state, Some(PollerStatus::Failed | PollerStatus::Canceled)).then(|| format!("its provisioning ended as {state:?}"));
        let location = Location { region: self.location, zone: self.zones.into_iter().flatten().next() };
        Ok(Some(Observation { name: self.name, location, revision: self.etag, failure, ..Observation::new(id, immutable, owner, state == Some(&PollerStatus::Succeeded), observed) }))
    }

    #[must_use]
    pub fn incomplete(&self) -> ProviderError { ProviderError::incomplete(PROVIDER, self.id.as_deref().or(self.name.as_deref()).unwrap_or("an Azure resource")) }
}

#[async_trait]
impl Rest for Subscription {
    type Endpoint = ResourceType;
    type Native = Resource<Value>;

    fn rows(&self, endpoint: ResourceType) -> BoxStream<'_, Result<(String, Resource<Value>), ProviderError>> {
        let first = resource_url(&self.id, &["providers", endpoint.namespace, endpoint.name], endpoint.version);
        let listed = stream::iter([first]).map_ok(|first| self.client.list(first)).try_flatten();
        listed.map_ok(move |native| self.expanded(endpoint, native)).try_buffered(16).try_filter_map(|native| ready(Ok(native.map(|native| (native.id.clone().unwrap_or_default(), native))))).boxed()
    }

    fn id(&self, endpoint: ResourceType, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(self.named_url(endpoint, &Lookup::Owner(owner).name("resource"))?.path().to_owned())) }

    async fn fetch(&self, endpoint: ResourceType, id: &str) -> Result<Option<Resource<Value>>, ProviderError> { self.native(endpoint, id).await }

    async fn tag(&self, endpoint: ResourceType, id: &str, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&self.url(endpoint, id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
    }

    async fn erase(&self, endpoint: ResourceType, id: &str, revision: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.change("delete the Azure resource", Method::Delete, &self.url(endpoint, id)?, revision.map(Revision::Match), request, None::<&Value>).await
    }
}
