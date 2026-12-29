use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Client, OperationResponse, PROVIDER, is_pending, provisioning};
use crate::errors::{ProviderError, Refusal, present};
use crate::http::omit_nulls;
use crate::provider::{Operation, OperationReceipt, Progress, Provider, Submission};
use crate::resource::{Location, Lookup, Observation, Owner};
use crate::supplier::{Kind, Natives, Scope};

// --- [VALUES] --------------------------------------------------------------------------

pub const COMPUTE_API: &str = "2026-04-01";
pub const DISK_API: &str = "2026-03-02";
pub const NETWORK_API: &str = "2026-03-01";

pub const VIRTUAL_MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
pub const NETWORK_INTERFACES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };
pub const PUBLIC_ADDRESSES: ResourceType = ResourceType { name: "publicIPAddresses", ..NETWORK_INTERFACES };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCE_PATHS]

#[derive(Debug, Clone, Copy)]
pub struct ResourceType {
    pub namespace: &'static str,
    pub name: &'static str,
    pub version: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceId<'path> {
    parent: &'path str,
    pub kind: &'path str,
    pub name: &'path str,
}

impl<'path> ResourceId<'path> {
    #[must_use]
    pub fn parse(path: &'path str) -> Option<Self> {
        let (collection, name) = path.rsplit_once('/')?;
        let (parent, kind) = collection.rsplit_once('/')?;
        (parent.starts_with('/') && [kind, name].into_iter().all(is_name)).then_some(Self { parent, kind, name })
    }

    #[must_use]
    pub fn resource_group(self) -> Option<&'path str> {
        let (subscriptions, _, groups, name) = self.parent.trim_start_matches('/').split('/').next_tuple()?;
        (subscriptions.eq_ignore_ascii_case("subscriptions") && groups.eq_ignore_ascii_case("resourceGroups") && is_name(name)).then_some(name)
    }

    #[must_use]
    pub fn parent(self, kind: &str, child: &str) -> Option<&'path str> { (self.kind.eq_ignore_ascii_case(child) && Self::parse(self.parent)?.kind.eq_ignore_ascii_case(kind)).then_some(self.parent) }
}

// --- [RESOURCE_REPRESENTATIONS]

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource<P> {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub location: Option<String>,
    pub etag: Option<String>,
    pub tags: Option<BTreeMap<String, String>>,
    pub properties: Option<P>,
    pub sku: Option<Sku>,
    pub zones: Option<Vec<String>>,
    pub managed_by: Option<String>,
    pub managed_by_extended: Option<Vec<String>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl<P> Resource<P> {
    pub fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }

    #[must_use]
    pub fn owner(&self) -> Option<Owner> { self.tag(Owner::KEY).and_then(Owner::parse) }

    pub fn path(&self) -> Result<&str, ProviderError> { self.id.as_deref().ok_or_else(|| self.incomplete()) }

    #[must_use]
    pub fn incomplete(&self) -> ProviderError { ProviderError::incomplete(PROVIDER, self.id.as_deref().or(self.name.as_deref()).unwrap_or("an Azure resource")) }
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

#[derive(Debug, Clone)]
pub struct ResourceIndex<P>(BTreeMap<String, Resource<P>>);

impl<P> Default for ResourceIndex<P> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

impl<P> Extend<Resource<P>> for ResourceIndex<P> {
    fn extend<Resources: IntoIterator<Item = Resource<P>>>(&mut self, resources: Resources) {
        self.0.extend(resources.into_iter().filter_map(|resource| Some((resource.id.as_ref()?.to_ascii_lowercase(), resource))));
    }
}

impl<P> ResourceIndex<P> {
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Resource<P>> { self.0.get(&id.to_ascii_lowercase()) }

    #[must_use]
    pub fn properties(&self, id: &str) -> Option<&P> { self.get(id)?.properties.as_ref() }

    pub fn values(&self) -> impl Iterator<Item = &Resource<P>> { self.0.values() }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Reference {
    pub id: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Sku {
    pub name: Option<String>,
    pub tier: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page<T> {
    pub value: Vec<T>,
    pub next_link: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum Revision<'revision> {
    New,
    Match(&'revision str),
}

// --- [NETWORK_INTERFACES]

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkProfile {
    pub network_interfaces: Vec<Resource<InterfaceSettings>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceSettings {
    pub primary: Option<bool>,
    pub delete_option: Option<DeleteOption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum DeleteOption {
    Delete,
    #[serde(other)]
    Detach,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInterface {
    #[serde(rename = "enableIPForwarding")]
    pub enable_ip_forwarding: Option<bool>,
    pub virtual_machine: Option<Reference>,
    #[serde(default)]
    pub ip_configurations: Vec<Resource<InterfaceAddress>>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceAddress {
    pub subnet: Option<Reference>,
    pub primary: Option<bool>,
    #[serde(rename = "publicIPAddress")]
    pub public_ip_address: Option<Reference>,
    #[serde(rename = "privateIPAddress")]
    pub private_ip_address: Option<String>,
    #[serde(rename = "privateIPAddressVersion")]
    pub private_ip_address_version: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

// --- [SUBSCRIPTIONS]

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
        let matches_resource = id.split('/').zip_longest(expected).all(|pair| pair.both().is_some_and(is_alike));
        matches_resource.ok_or_else(|| PROVIDER.refuse(id, "it identifies no resource of this kind in the subscription"))?;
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

    pub async fn related<P>(&self, kind: ResourceType, ids: BTreeSet<String>) -> Result<ResourceIndex<P>, ProviderError>
    where P: DeserializeOwned + Send + 'static {
        match ids.iter().filter_map(|id| self.url(kind, id).ok()).collect::<Vec<_>>().as_slice() {
            [] => Ok(ResourceIndex::default()),
            [only] => stream::once(self.client.resource(only)).try_filter_map(|found| ready(Ok(found))).try_collect().await,
            _ => self.resources(kind).try_collect().await,
        }
    }

    pub fn tracked(&self, owner: Uuid, body: Value) -> Result<Value, ProviderError> {
        let location = body.get("location").cloned().map_or_else(|| self.region().map(Value::from), Ok)?;
        Ok([json!({ "location": location, "tags": { (Owner::KEY): owner } }), body]
            .into_iter()
            .filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None })
            .flatten()
            .collect())
    }

    pub async fn put<T: Kind<Self, Native = Resource<Value>>>(&self, request: &T::Request<'_>, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let id = T::id(self, request, owner)?.ok_or_else(|| PROVIDER.uncreatable(owner))?;
        self.place(T::ENDPOINT, &id, owner, if T::MARKS { self.tracked(owner, body)? } else { body }).await
    }

    pub async fn place(&self, kind: ResourceType, id: &str, request: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let url = self.url(kind, id)?;
        let operation = self.client.change(Method::Put, &url, Some(Revision::New), request, Some(&omit_nulls(body))).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn discard(&self, kind: ResourceType, id: &str, revision: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.change(Method::Delete, &self.url(kind, id)?, revision.map(Revision::Match), request, None::<&Value>).await
    }

    pub async fn patch<T: Kind<Self, Native = Resource<Value>>>(&self, found: &Observation<T>, request: Uuid, body: Value) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(T::ENDPOINT, &found.identity.id)?;
        self.client.change(Method::Patch, &url, found.revision.as_deref().map(Revision::Match), request, Some(&omit_nulls(body))).await
    }

    pub async fn act<T: Kind<Self, Native = Resource<Value>>>(&self, id: &str, step: &str, query: &[(&str, &str)], request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
        let mut url = self.url(T::ENDPOINT, id)?;
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, id))?.push(step);
        url.query_pairs_mut().extend_pairs(query);
        self.client.change(Method::Post, &url, None, request, body).await
    }

    pub async fn edit<P>(&self, kind: ResourceType, id: &str, attempt: Uuid, change: impl Fn(&mut Resource<P>) -> Result<(), ProviderError> + Send + Sync) -> Result<Option<Operation>, ProviderError>
    where P: DeserializeOwned + Serialize + Send {
        let (url, holder) = (self.url(kind, id)?, OnceLock::new());
        let send = async || {
            let mut native = self.client.resource::<P>(&url).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
            (*holder.get_or_init(|| native.owner()) == native.owner()).ok_or_else(|| PROVIDER.refuse(id, Refusal::Foreign))?;
            let etag = native.etag.clone().ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
            change(&mut native)?;
            self.client.change(Method::Put, &url, Some(Revision::Match(&etag)), attempt, Some(&omit_nulls(json!(native)))).await
        };
        send.retry(ExponentialBuilder::default().with_jitter()).when(|error| error.status() == Some(StatusCode::PRECONDITION_FAILED)).await
    }
}

#[async_trait]
impl Scope for Subscription {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        let Some(response) = present(self.client.read(&receipt.decode::<String>(PROVIDER)?).await)? else { return Ok(Progress::Expired) };
        let report = OperationResponse::of(&response)?;
        Ok(match report.state() {
            Some(state @ (PollerStatus::Failed | PollerStatus::Canceled)) => Progress::Failed { reason: format!("it ended as {state:?}: {}", report.error) },
            state if state.as_ref().map_or(response.status == StatusCode::ACCEPTED, is_pending) => Progress::Pending { after: response.retry_after() },
            _ => Progress::Finished,
        })
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_name(segment: &str) -> bool { !matches!(segment, "" | "." | "..") }

#[must_use]
pub fn failure(state: Option<&PollerStatus>) -> Option<String> {
    state.filter(|state| matches!(state, PollerStatus::Failed | PollerStatus::Canceled)).map(|state| format!("its provisioning ended as {state:?}"))
}
