use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Client, PROVIDER, Page, Resource, Revision, identified_url, resource_url};
use crate::errors::ProviderError;
use crate::provider::{Operation, Progress, Provider};
use crate::resource::{Location, Lookup, Observation, Owner, Scope, Submission};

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
    pub fn zones(&self) -> Vec<&str> { self.location.zone.iter().map(String::as_str).collect() }

    pub fn list<P>(&self, kind: ResourceType) -> BoxStream<'_, Result<Resource<P>, ProviderError>>
    where P: DeserializeOwned + Send + 'static {
        let first = resource_url(&self.id, &["providers", kind.namespace, kind.name], kind.version);
        let pages = stream::iter([first]).map_ok(|first| self.client.list(first, |page: &mut Page<Resource<P>>| page.next_link.take())).try_flatten();
        pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok))).try_flatten().boxed()
    }

    pub async fn find<P>(&self, kind: ResourceType, lookup: Lookup<'_>, query: Option<(&str, &str)>) -> Result<Option<Resource<P>>, ProviderError>
    where P: DeserializeOwned {
        let mut url = match lookup {
            Lookup::Id(id) => self.url(kind, id),
            Lookup::Owner(_) => self.named_url(kind, &lookup.name("resource")),
        }?;
        let id = url.path().to_owned();
        url.query_pairs_mut().extend_pairs(query);
        Ok(self.client.resource::<P>(&url).await?.map(|found| Resource { id: Some(id), ..found }))
    }

    pub async fn create(&self, kind: ResourceType, name: &str, owner: Uuid, settings: Value) -> Result<Submission, ProviderError> {
        let url = self.named_url(kind, name)?;
        let mut body = json!({ "location": self.region()?, "tags": { (Owner::KEY): owner } });
        if let (Some(fields), Value::Object(stated)) = (body.as_object_mut(), stated(settings)) {
            fields.extend(stated);
        }
        let operation = self.client.change("create the Azure resource", Method::Put, &url, Some(Revision::New), owner, Some(&body)).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn change<T>(&self, kind: ResourceType, method: Method, found: &Observation<T>, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(kind, &found.identity.id)?;
        self.client.change("change the Azure resource", method, &url, found.revision.as_deref().map(Revision::Match), request, body).await
    }

    pub async fn mark(&self, kind: ResourceType, id: &str, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&self.url(kind, id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await.map(|()| None)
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

impl<P> Resource<P> {
    #[must_use]
    pub fn owner(&self) -> Option<Owner> { self.tag(Owner::KEY).map(Owner::from) }

    pub fn observe<T>(self, describe: impl FnOnce(&Self, &P) -> Option<(String, Option<PollerStatus>, T)>) -> Result<Observation<T>, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, self.id.as_deref().or(self.name.as_deref()).unwrap_or("an Azure resource"));
        let (immutable, state, observed) = self.properties.as_ref().and_then(|properties| describe(&self, properties)).ok_or_else(missing)?;
        let id = self.id.clone().ok_or_else(missing)?;
        let failure = matches!(state, Some(PollerStatus::Failed | PollerStatus::Canceled)).then(|| format!("its provisioning ended as {state:?}"));
        Ok(Observation {
            name: self.name.clone(),
            location: Location { region: self.location.clone(), zone: self.zones.first().cloned() },
            revision: self.etag.clone(),
            failure,
            ..Observation::new(id, immutable, self.owner(), state == Some(PollerStatus::Succeeded), observed)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn stated(settings: Value) -> Value {
    let is_absent = |value: &Value| value.is_null() || value.as_array().is_some_and(Vec::is_empty);
    match settings {
        Value::Object(fields) => fields.into_iter().filter(|(_, value)| !is_absent(value)).map(|(field, value)| (field, stated(value))).collect(),
        Value::Array(items) => items.into_iter().map(stated).collect(),
        value => value,
    }
}
