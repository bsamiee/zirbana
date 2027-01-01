use core::net::{IpAddr, Ipv4Addr};
use core::{future::ready, iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use reqwest::{Method, Url};
use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser};
use serde_json::{Map, Value, json};
use serde_path_to_error::Track;
use uuid::Uuid;

use super::{Client, PROVIDER, location_name, progress};
use crate::errors::{ProviderError, Refusal, Status, present};
use crate::natives::{Endpoint, Kind, Natives};
use crate::operations::{Operation, Progress};
use crate::orders::{Guarantees, Idempotency, Submission};
use crate::polling::uncontended;
use crate::provider::Provider;
use crate::resource::{Condition, Location, Lookup, Observation, Owner, Ownership};
use crate::supplier::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PATHS]

#[derive(Debug, Clone, Copy)]
pub struct ResourceType {
    pub namespace: &'static str,
    pub name: &'static str,
    pub version: &'static str,
}

impl ResourceType {
    pub fn child(self, parent: &str, owner: Uuid) -> String { format!("{parent}/{}/{}", self.name.rsplit('/').next().unwrap_or_default().to_ascii_lowercase(), Owner::name(NAME, owner)) }

    fn ownership(self) -> Ownership { if self.name.contains('/') { Ownership::ReadOnly } else { Ownership::Writable } }
}

impl Endpoint for ResourceType {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceId<'path> {
    parent: &'path str,
    pub kind: &'path str,
}

impl<'path> ResourceId<'path> {
    pub fn parse(path: &'path str) -> Option<Self> {
        let (collection, name) = path.rsplit_once('/')?;
        let (parent, kind) = collection.rsplit_once('/')?;
        (parent.starts_with('/') && [kind, name].into_iter().all(is_name)).then_some(Self { parent, kind })
    }

    pub fn resource_group(self) -> Option<&'path str> {
        let (subscriptions, _, groups, name) = self.parent.trim_start_matches('/').split('/').next_tuple()?;
        (subscriptions.eq_ignore_ascii_case("subscriptions") && groups.eq_ignore_ascii_case("resourceGroups") && is_name(name)).then_some(name)
    }

    pub fn parent(self, kind: &str, child: &str) -> Option<&'path str> { (self.kind.eq_ignore_ascii_case(child) && Self::parse(self.parent)?.kind.eq_ignore_ascii_case(kind)).then_some(self.parent) }
}

// --- [REPRESENTATIONS]

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", remote = "Resource")]
pub struct Resource<P> {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub location: Option<String>,
    pub etag: Option<String>,
    pub tags: Option<BTreeMap<String, String>>,
    pub properties: P,
    pub sku: Option<Sku>,
    pub zones: Option<Vec<String>>,
    pub managed_by: Option<String>,
    pub managed_by_extended: Option<Vec<String>>,
    #[serde(skip)]
    pub received: Map<String, Value>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

impl<P> Resource<P> {
    pub fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }
    pub fn owner(&self) -> Option<Owner> { self.tag(Owner::KEY).map_or_else(|| Owner::named(NAME, self.id.as_deref()?.rsplit('/').next()?), Owner::parse) }
    pub fn guid(&self) -> Option<&str> { self.received.get("resourceGuid")?.as_str() }
    pub fn created_at(&self) -> Option<&str> { self.rest.get("systemData")?.get("createdAt")?.as_str() }
    pub fn path(&self) -> Result<&str, ProviderError> { self.id.as_deref().ok_or_else(|| self.incomplete()) }
    pub fn incomplete(&self) -> ProviderError { ProviderError::incomplete(PROVIDER, self.id.as_deref().or(self.name.as_deref()).unwrap_or("an Azure resource")) }

    pub fn condition(&self) -> Condition {
        match self.received.get("provisioningState").and_then(Value::as_str).map(PollerStatus::from) {
            Some(PollerStatus::Succeeded) => Condition::Ready,
            Some(ended @ (PollerStatus::Failed | PollerStatus::Canceled)) => Condition::Failed(format!("its provisioning ended as {ended:?}")),
            Some(PollerStatus::UnknownValue(step)) if step.eq_ignore_ascii_case("deleting") => Condition::Leaving,
            Some(PollerStatus::InProgress | PollerStatus::UnknownValue(_)) | None => Condition::Pending,
        }
    }

    pub fn into_parts(self) -> (Resource<()>, P) { (Resource { properties: (), ..self }, self.properties) }

    pub fn observe<T>(self, immutable: Option<String>, observed: T) -> Result<Observation<T>, ProviderError> {
        let (condition, owner, missing) = (self.condition(), self.owner(), self.incomplete());
        let (id, immutable) = self.id.zip(immutable).ok_or(missing)?;
        let location = Location { region: self.location.as_deref().map(location_name), zone: self.zones.into_iter().flatten().exactly_one().ok() };
        Ok(Observation { name: self.name, location, revision: self.etag, ..Observation::new(id, immutable, owner, condition, observed) })
    }
}

impl<'wire, P: DeserializeOwned> Deserialize<'wire> for Resource<P> {
    fn deserialize<D: Deserializer<'wire>>(wire: D) -> Result<Self, D::Error> {
        let (mut native, mut track) = (Map::<String, Value>::deserialize(wire)?, Track::new());
        let received = native.entry("properties").or_insert_with(|| json!({})).as_object().cloned().unwrap_or_default();
        let resource = Self::deserialize(serde_path_to_error::Deserializer::new(Value::Object(native), &mut track));
        resource.map(|resource| Self { received, ..resource }).map_err(|error| D::Error::custom(format_args!("{}: {error}", track.path())))
    }
}

impl<P: Serialize> Serialize for Resource<P> {
    fn serialize<S: Serializer>(&self, wire: S) -> Result<S::Ok, S::Error> {
        let mut native = Self::serialize(self, serde_json::value::Serializer).map_err(<S::Error as ser::Error>::custom)?;
        if let Some(Value::Object(properties)) = native.get_mut("properties") {
            let is_stated = |(name, value): &(String, Value)| self.received.contains_key(name) || !value.is_null() && value.as_array().is_none_or(|values| !values.is_empty());
            *properties = iter::chain(self.received.clone(), mem::take(properties).into_iter().filter(is_stated)).collect();
        }
        native.serialize(wire)
    }
}

#[derive(Debug, Clone)]
pub struct ResourceIndex<P>(BTreeMap<String, Resource<P>>);

impl<P> ResourceIndex<P> {
    pub fn get(&self, id: &str) -> Option<&Resource<P>> { self.0.get(&id.to_ascii_lowercase()) }
    pub fn values(&self) -> impl Iterator<Item = &Resource<P>> { self.0.values() }
}

impl<P> Default for ResourceIndex<P> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

impl<P> Extend<Resource<P>> for ResourceIndex<P> {
    fn extend<Resources: IntoIterator<Item = Resource<P>>>(&mut self, resources: Resources) {
        self.0.extend(resources.into_iter().filter_map(|resource| Some((resource.id.as_ref()?.to_ascii_lowercase(), resource))));
    }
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

#[derive(Debug, Clone, Copy)]
pub enum Revision<'revision> {
    New,
    Match(&'revision str),
}

// --- [NETWORKING]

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
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicAddress {
    pub resource_guid: Option<String>,
    pub ip_address: Option<IpAddr>,
    pub delete_option: Option<DeleteOption>,
    pub ip_configuration: Option<Reference>,
    pub nat_gateway: Option<Reference>,
}

impl PublicAddress {
    pub fn is_bundled(&self) -> bool { self.delete_option == Some(DeleteOption::Delete) }
    pub const fn ipv4(&self) -> Option<Ipv4Addr> { if let Some(IpAddr::V4(address)) = self.ip_address { Some(address) } else { None } }
}

// --- [SUBSCRIPTIONS]

#[derive(Debug, Clone)]
pub struct Subscription {
    pub mut(self) client: Client,
    pub mut(self) id: String,
    pub mut(self) group: Option<String>,
    pub mut(self) location: Location,
}

impl Subscription {
    pub fn new(client: Client, id: &str, group: Option<&str>, location: Location) -> Self {
        let region = location.region.as_deref().map(location_name);
        Self { client, id: id.to_ascii_lowercase(), group: group.map(str::to_owned), location: Location { region, ..location } }
    }

    pub fn zones(&self) -> Option<[&str; 1]> { self.location.zone.as_deref().map(|zone| [zone]) }

    pub fn provider_url<'path>(&'path self, kind: ResourceType, path: impl IntoIterator<Item = &'path str>) -> Result<Url, ProviderError> {
        self.resource_url(["providers", kind.namespace].into_iter().chain(path), kind.version)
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

    pub fn below(&self, kind: ResourceType, id: &str, path: &[&str]) -> Result<Url, ProviderError> {
        let mut url = self.url(kind, id)?;
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, id))?.extend(path);
        Ok(url)
    }

    pub fn resources<P: DeserializeOwned + Send + 'static>(&self, kind: ResourceType) -> BoxStream<'_, Result<Resource<P>, ProviderError>> {
        stream::iter([self.provider_url(kind, [kind.name])]).map_ok(|first| self.client.rows(first)).try_flatten().boxed()
    }

    pub async fn related<P: DeserializeOwned + Send + 'static>(&self, kind: ResourceType, ids: BTreeSet<String>) -> Result<ResourceIndex<P>, ProviderError> {
        match ids.iter().filter_map(|id| self.url(kind, id).ok()).collect::<Vec<_>>().as_slice() {
            [] => Ok(ResourceIndex::default()),
            [only] => stream::once(self.client.resource(only)).try_filter_map(|found| ready(Ok(found))).try_collect().await,
            _ => self.resources(kind).try_collect().await,
        }
    }

    pub async fn put<T: Kind<Self>>(&self, request: &T::Request<'_>, owner: Uuid, body: Value) -> Result<Submission, ProviderError>
    where Self: Natives<T::Native, Endpoint = ResourceType> {
        let id = T::id(self, request, owner)?.ok_or_else(|| PROVIDER.uncreatable(owner))?;
        self.place(T::ENDPOINT, &id, owner, body).await
    }

    pub async fn place(&self, kind: ResourceType, id: &str, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        let url = self.url(kind, id)?;
        let region = || body.get("location").cloned().map_or_else(|| self.region().map(Value::from), Ok);
        let marked = || region().map(|region| json!({ "location": region, "tags": { (Owner::KEY): owner } }));
        let marks = (kind.ownership() == Ownership::Writable).then(marked).transpose()?;
        let parts = iter::chain(marks, [body]).filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None });
        let operation = self.client.change(Method::PUT, &url, Some(Revision::New), owner, Some(&parts.flatten().collect::<Value>())).await?;
        Ok(Submission::new(url.path(), operation))
    }

    pub async fn discard(&self, kind: ResourceType, id: &str, revision: Option<&str>, request: Uuid) -> Result<Operation, ProviderError> {
        self.client.change(Method::DELETE, &self.url(kind, id)?, revision.map(Revision::Match), request, None::<&Value>).await
    }

    pub async fn patch<T: Kind<Self>>(&self, found: &Observation<T>, request: Uuid, body: Value) -> Result<Operation, ProviderError>
    where Self: Natives<T::Native, Endpoint = ResourceType> {
        let url = self.url(T::ENDPOINT, &found.identity.id)?;
        self.client.change(Method::PATCH, &url, found.revision.as_deref().map(Revision::Match), request, Some(&body)).await
    }

    pub async fn act(&self, kind: ResourceType, id: &str, step: &str, query: &[(&str, &str)], request: Uuid, body: Option<&Value>) -> Result<Operation, ProviderError> {
        let mut url = self.below(kind, id, &[step])?;
        url.query_pairs_mut().extend_pairs(query);
        self.client.change(Method::POST, &url, None, request, body).await
    }

    pub async fn merge_tags(&self, kind: ResourceType, id: &str, tags: &(impl Serialize + Sync), attempt: Uuid) -> Result<Operation, ProviderError> {
        let url = self.below(ResourceType { version: "2021-04-01", ..kind }, id, &["providers", "Microsoft.Resources", "tags", "default"])?;
        self.client.change(Method::PATCH, &url, None, attempt, Some(&json!({ "operation": "Merge", "properties": { "tags": tags } }))).await
    }

    pub async fn edit<P>(&self, kind: ResourceType, id: &str, attempt: Uuid, change: impl Fn(&mut Resource<P>) -> Result<(), ProviderError> + Send + Sync) -> Result<Operation, ProviderError>
    where P: DeserializeOwned + Serialize + Send {
        let (url, holder) = (self.url(kind, id)?, OnceLock::new());
        let send = async || {
            let mut native = self.client.resource::<P>(&url).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
            (*holder.get_or_init(|| native.owner()) == native.owner()).ok_or_else(|| PROVIDER.refuse(id, Refusal::Foreign))?;
            let etag = native.etag.clone().ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
            change(&mut native)?;
            self.client.change(Method::PUT, &url, Some(Revision::Match(&etag)), attempt, Some(&json!(native))).await
        };
        uncontended(self.limits(), Status::Changed, send).await
    }

    fn resource_url<'path>(&'path self, path: impl IntoIterator<Item = &'path str>, version: &str) -> Result<Url, ProviderError> {
        let mut url = self.client.url(["subscriptions", &self.id].into_iter().chain(path))?;
        url.query_pairs_mut().append_pair("api-version", version);
        Ok(url)
    }
}

#[async_trait]
impl Scope for Subscription {
    fn provider(&self) -> Provider { PROVIDER }
    fn location(&self) -> &Location { &self.location }
    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        match present(self.client.read(&PROVIDER.decode::<String>(receipt)?).await) {
            Ok(answer) => answer.map_or(Ok(Progress::Expired), |response| progress(&response)),
            Err(ProviderError::Answered { status, answer, body, .. }) if matches!(answer.status, Status::Conflict | Status::Changed | Status::Locked | Status::Invalid) =>
                Ok(Progress::Failed { reason: format!("it ended with {status}: {body}") }),
            Err(unread) => Err(unread),
        }
    }
}

impl<P: DeserializeOwned + Clone + Send + Sync + 'static> Natives<Resource<P>> for Subscription {
    type Endpoint = ResourceType;
    type Order = Value;

    fn guarantees(endpoint: ResourceType) -> Guarantees { Guarantees { ownership: endpoint.ownership(), idempotency: Idempotency::Name } }

    fn rows(&self, endpoint: ResourceType, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Resource<P>, ProviderError>> {
        let wanted = lookup.and_then(|lookup| if let Lookup::Owner(owner) = lookup { Some(Owner::Request(owner)) } else { None });
        self.resources(endpoint).try_filter(move |found: &Resource<P>| ready(wanted.is_none() || found.owner() == wanted)).boxed()
    }

    async fn fetch(&self, endpoint: ResourceType, id: &str) -> Result<Option<Resource<P>>, ProviderError> {
        let url = self.url(endpoint, id)?;
        let id = if id.contains('/') { id } else { url.path() };
        Ok(self.client.resource(&url).await?.map(|found| Resource { id: Some(id.to_owned()), ..found }))
    }

    fn id(&self, endpoint: ResourceType, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(self.url(endpoint, &Owner::name(NAME, owner))?.path().to_owned())) }

    async fn submit(&self, endpoint: ResourceType, id: Option<String>, owner: Uuid, body: Value) -> Result<Submission, ProviderError> {
        self.place(endpoint, &id.ok_or_else(|| PROVIDER.uncreatable(owner))?, owner, body).await
    }

    async fn tag<T: Sync>(&self, endpoint: ResourceType, found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        self.merge_tags(endpoint, &found.identity.id, &json!({ (Owner::KEY): owner }), owner).await
    }

    async fn erase<T: Sync>(&self, endpoint: ResourceType, found: &Observation<T>, request: Uuid) -> Result<Operation, ProviderError> {
        self.discard(endpoint, &found.identity.id, found.revision.as_deref(), request).await
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub const VIRTUAL_MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: "2026-04-01" };
pub const NETWORK_INTERFACES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "networkInterfaces", version: "2026-03-01" };
pub const PUBLIC_ADDRESSES: ResourceType = ResourceType { name: "publicIPAddresses", ..NETWORK_INTERFACES };

const NAME: &str = "resource";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_name(segment: &str) -> bool { !matches!(segment, "" | "." | "..") }
