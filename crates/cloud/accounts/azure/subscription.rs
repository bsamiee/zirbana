use core::future::ready;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use backon::{ExponentialBuilder, Retryable};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use super::resources::is_name;
use super::{Client, PROVIDER, Report, Resource, Revision, is_pending, provisioning};
use crate::errors::{ProviderError, Refusal, present};
use crate::http::stated;
use crate::provider::{Operation, Progress, Provider, Submission};
use crate::resource::{Location, Lookup, Observation, Owner};
use crate::supplier::{Kind, Natives, Scope};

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
    pub fn resource_url<'path>(&'path self, path: impl IntoIterator<Item = &'path str>, version: &str) -> Result<Url, ProviderError> {
        let mut url = self.client.api.url(["subscriptions", &self.id].into_iter().chain(path))?;
        url.query_pairs_mut().append_pair("api-version", version);
        Ok(url)
    }

    pub fn url(&self, kind: ResourceType, id: &str) -> Result<Url, ProviderError> {
        if !id.contains('/') {
            let group = self.group.as_deref().ok_or_else(|| PROVIDER.refuse(id, "naming it needs a resource group"))?;
            return self.resource_url(["resourceGroups", group, "providers", kind.namespace, kind.name, id], kind.version);
        }
        let expected = [Some(""), Some("subscriptions"), Some(&*self.id), Some("resourceGroups"), None, Some("providers"), Some(kind.namespace)];
        let expected = expected.into_iter().chain(kind.name.split('/').flat_map(|name| [Some(name), None]));
        let is_alike = |(part, name): (&str, Option<&str>)| name.map_or_else(|| is_name(part), |name| part.eq_ignore_ascii_case(name));
        let is_own = id.split('/').zip_longest(expected).all(|pair| pair.both().is_some_and(is_alike));
        is_own.ok_or_else(|| PROVIDER.refuse(id, "it identifies no resource of this kind in the subscription"))?;
        let mut url = self.resource_url([], kind.version)?;
        url.set_path(id);
        Ok(url)
    }

    #[must_use]
    pub fn zones(&self) -> Option<[&str; 1]> { self.location.zone.as_deref().map(|zone| [zone]) }

    pub fn resources<P>(&self, kind: ResourceType) -> BoxStream<'_, Result<Resource<P>, ProviderError>>
    where P: DeserializeOwned + Send + 'static {
        stream::iter([self.resource_url(["providers", kind.namespace, kind.name], kind.version)]).map_ok(|first| self.client.list(first)).try_flatten().boxed()
    }

    pub fn tracked(&self, owner: Uuid, body: Value) -> Result<Value, ProviderError> {
        let location = body.get("location").cloned().map_or_else(|| self.region().map(Value::from), Ok)?;
        let stated = [json!({ "location": location, "tags": { (Owner::KEY): owner } }), body].into_iter().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None });
        Ok(stated.flatten().collect())
    }

    pub async fn put<T: Kind<Self, Native = Resource<Value>>>(&self, request: &T::Request<'_>, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let id = T::id(self, request, owner)?.ok_or_else(|| PROVIDER.uncreatable(owner))?;
        self.place(T::ENDPOINT, &id, owner, if T::MARKS { self.tracked(owner, body)? } else { body }).await
    }

    pub async fn place(&self, kind: ResourceType, id: &str, request: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let url = self.url(kind, id)?;
        let operation = self.client.change(Method::Put, &url, Some(Revision::New), request, Some(&stated(body))).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn discard(&self, kind: ResourceType, id: &str, revision: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.change(Method::Delete, &self.url(kind, id)?, revision.map(Revision::Match), request, None::<&Value>).await
    }

    pub async fn patch<T: Kind<Self, Native = Resource<Value>>>(&self, found: &Observation<T>, request: Uuid, body: Value) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(T::ENDPOINT, &found.identity.id)?;
        self.client.change(Method::Patch, &url, found.revision.as_deref().map(Revision::Match), request, Some(&stated(body))).await
    }

    pub async fn edit<P>(&self, kind: ResourceType, id: &str, attempt: Uuid, change: impl Fn(&mut Resource<P>) -> Result<(), ProviderError> + Send + Sync) -> Result<Option<Operation>, ProviderError>
    where P: DeserializeOwned + Serialize + Send {
        let url = self.url(kind, id)?;
        let send = async || {
            let mut native = self.client.resource::<P>(&url).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
            let etag = native.etag.clone().ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
            change(&mut native)?;
            self.client.change(Method::Put, &url, Some(Revision::Match(&etag)), attempt, Some(&stated(json!(native)))).await
        };
        send.retry(ExponentialBuilder::default().with_jitter()).when(|error| error.status() == Some(StatusCode::PRECONDITION_FAILED)).await
    }
}

#[async_trait]
impl Scope for Subscription {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let Some(response) = present(self.client.read(&operation.receipt::<String>(PROVIDER)?).await)? else { return Ok(Progress::Expired) };
        let report = Report::of(&response)?;
        Ok(match report.state() {
            Some(state @ (PollerStatus::Failed | PollerStatus::Canceled)) => Progress::Failed { reason: format!("it ended as {state:?}: {}", report.error) },
            state if state.as_ref().map_or(response.status == StatusCode::ACCEPTED, is_pending) => Progress::Pending { after: response.retry_after() },
            _ => Progress::Finished,
        })
    }
}

impl Resource<Value> {
    pub fn decode<P: DeserializeOwned>(&self) -> Result<P, ProviderError> { PROVIDER.decode(self.properties.as_ref().ok_or_else(|| self.incomplete())?) }

    #[must_use]
    pub fn provisioning(&self) -> Option<PollerStatus> { provisioning(self.properties.as_ref()?) }

    pub fn observe<T>(self, immutable: Option<String>, observed: T) -> Result<Observation<T>, ProviderError> {
        let state = self.provisioning();
        let (id, immutable) = self.id.clone().zip(immutable).ok_or_else(|| self.incomplete())?;
        let owner = self.owner();
        let location = Location { region: self.location, zone: self.zones.into_iter().flatten().exactly_one().ok() };
        Ok(Observation { name: self.name, location, revision: self.etag, failure: failure(state.as_ref()), ..Observation::new(id, immutable, owner, state == Some(PollerStatus::Succeeded), observed) })
    }
}

impl<P> Resource<P> {
    pub fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }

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

    fn rows(&self, endpoint: ResourceType, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Resource<Value>, ProviderError>> {
        let wanted = lookup.and_then(|lookup| if let Lookup::Owner(owner) = lookup { Some(Owner::Request(owner)) } else { None });
        self.resources(endpoint).try_filter(move |found| ready(wanted.is_none() || found.owner() == wanted)).boxed()
    }

    async fn fetch(&self, endpoint: ResourceType, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = self.url(endpoint, id)?;
        let id = if id.contains('/') { id } else { url.path() };
        Ok(self.client.resource(&url).await?.map(|found| Resource { id: Some(id.to_owned()), ..found }))
    }

    fn id(&self, endpoint: ResourceType, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(self.url(endpoint, &Owner::name("resource", owner))?.path().to_owned())) }

    async fn tag<T: Sync>(&self, endpoint: ResourceType, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&self.url(endpoint, &found.identity.id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
    }

    async fn erase<T: Sync>(&self, endpoint: ResourceType, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.discard(endpoint, &found.identity.id, found.revision.as_deref(), request).await
    }
}
