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
use crate::kind::{Kind, Natives};
use crate::resource::{Location, Lookup, Observation, Owner};
use crate::supplier::Scope;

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
    pub fn url(&self, kind: ResourceType, id: &str) -> Result<Url, ProviderError> {
        if id.contains('/') { identified_url(&self.id, id, kind.namespace, kind.name, kind.version) } else { self.named_url(kind, id) }
    }

    pub fn region(&self) -> Result<&str, ProviderError> { self.location.region.as_deref().ok_or_else(|| PROVIDER.refuse("an Azure resource", "creating it needs a region")) }

    #[must_use]
    pub fn zones(&self) -> Option<[&str; 1]> { self.location.zone.as_deref().map(|zone| [zone]) }

    pub fn resources<P>(&self, kind: ResourceType) -> BoxStream<'_, Result<Resource<P>, ProviderError>>
    where P: DeserializeOwned + Send + 'static {
        let first = resource_url(&self.id, &["providers", kind.namespace, kind.name], kind.version);
        stream::iter([first]).map_ok(|first| self.client.list(first)).try_flatten().boxed()
    }

    pub fn tracked(&self, owner: Uuid, body: Value) -> Result<Value, ProviderError> {
        let location = body.get("location").cloned().map_or_else(|| self.region().map(Value::from), Ok)?;
        let stated = [json!({ "location": location, "tags": { (Owner::KEY): owner } }), body].into_iter().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None });
        Ok(stated.flatten().collect())
    }

    pub async fn put<T: Kind<Self, Native = Resource<Value>>>(&self, name: &str, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let (url, body) = (self.url(T::ENDPOINT, name)?, if T::MARKS { self.tracked(owner, body)? } else { body });
        let operation = self.client.change(Method::Put, &url, Some(Revision::New), owner, Some(&stated(body))).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn patch<T: Kind<Self, Native = Resource<Value>>>(&self, found: &Observation<T>, request: Uuid, body: Value) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(T::ENDPOINT, &found.identity.id)?;
        self.client.change(Method::Patch, &url, found.revision.as_deref().map(Revision::Match), request, Some(&stated(body))).await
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
        let owner = self.owner();
        let location = Location { region: self.location, zone: self.zones.into_iter().flatten().next() };
        Ok(Observation { name: self.name, location, revision: self.etag, failure: failure(state), ..Observation::new(id, immutable, owner, state == Some(&PollerStatus::Succeeded), observed) })
    }
}

impl<P> Resource<P> {
    #[must_use]
    pub fn owner(&self) -> Option<Owner> { self.tag(Owner::KEY).map(|mark| mark.to_owned().into()) }

    pub fn path(&self) -> Result<&str, ProviderError> { self.id.as_deref().ok_or_else(|| self.incomplete()) }

    #[must_use]
    pub fn incomplete(&self) -> ProviderError { ProviderError::incomplete(PROVIDER, self.id.as_deref().or(self.name.as_deref()).unwrap_or("an Azure resource")) }
}

#[must_use]
pub fn failure(state: Option<&PollerStatus>) -> Option<String> {
    state.filter(|state| matches!(state, PollerStatus::Failed | PollerStatus::Canceled)).map(|state| format!("its provisioning ended as {state:?}"))
}

#[async_trait]
impl Natives<Resource<Value>> for Subscription {
    type Endpoint = ResourceType;

    fn rows(&self, endpoint: ResourceType, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Resource<Value>, ProviderError>> { self.resources(endpoint) }

    async fn fetch(&self, endpoint: ResourceType, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = self.url(endpoint, id)?;
        Ok(self.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    fn id(&self, endpoint: ResourceType, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(self.named_url(endpoint, &Owner::name("resource", owner))?.path().to_owned())) }

    async fn tag<T: Sync>(&self, endpoint: ResourceType, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&self.url(endpoint, &found.identity.id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
    }

    async fn erase<T: Sync>(&self, endpoint: ResourceType, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.change(Method::Delete, &self.url(endpoint, &found.identity.id)?, found.revision.as_deref().map(Revision::Match), request, None::<&Value>).await
    }
}
