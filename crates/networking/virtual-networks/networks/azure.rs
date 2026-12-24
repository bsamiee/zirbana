use core::any::Any;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, NETWORK_API, Reference, ResourceId, Revision, is_pending, resource_url};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use self::routes::SubnetRoutes;
use super::{Lookup, Network, NetworkProvider, NetworkSpec, Outcome, SubnetSpec};
use crate::peerings::{Pair, PeeringProvider};
use crate::routes::RouteProvider;

// --- [MODULES] -------------------------------------------------------------------------

mod internet_access;
mod peerings;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub subscription: String,
    pub resource_group: String,
    pub region: String,
}

#[async_trait(?Send)]
impl NetworkProvider for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> { if spec.prefixes.is_empty() { Err(refused("a virtual network", "creating it needs an address range")) } else { Ok(()) } }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }

    // --- [NETWORKS]

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let url = self.network_url(subject)?;
        let Some(found) = self.client.resource::<VirtualNetwork>(&url).await? else { return Ok(None) };
        let is_foreign = matches!(lookup, Lookup::Owner(owner) if found.tag("owner") != Some(owner));
        let is_here = found.location.as_ref().is_some_and(|region| region.eq_ignore_ascii_case(&self.region));
        (!is_foreign && is_here).ok_or_else(|| refused(subject, "the network with the matching name has another owner or region"))?;
        let properties = found.properties.ok_or_else(|| missing(subject))?;
        let identity = properties.resource_guid.ok_or_else(|| missing(subject))?.to_ascii_lowercase();
        let prefixes = properties.address_space.ok_or_else(|| missing(subject))?.address_prefixes;
        Ok(Some(Network { id: canonical(&url), identity, revision: found.etag, prefixes, ready: is_ready(subject, properties.provisioning_state.as_ref())? }))
    }

    async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = json!({ "location": self.region, "tags": { "owner": owner, "request": request }, "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } } });
        let operation = self.submit(&self.network_url(owner)?, Some(&body), Revision::New, request).await?;
        outcome(owner, operation, async || self.read(Lookup::Owner(owner)).await).await
    }

    async fn delete(&self, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.submit(&self.network_url(&network.id)?, None, matching(network)?, request).await }

    // --- [SUBNETS]

    async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let url = self.subnet_url(&spec.parent.id, subject)?;
        let Some(found) = self.client.resource::<Subnet>(&url).await? else { return Ok(None) };
        if let Lookup::Owner(owner) = lookup {
            self.subnet_metadata(spec, owner).await?.ok_or_else(|| refused(owner, "the subnet with the matching name has another owner"))?;
        }
        let properties = found.properties.ok_or_else(|| missing(subject))?;
        let ready = is_ready(subject, properties.provisioning_state.as_ref())?;
        let id = canonical(&url);
        Ok(Some(Network { id: id.clone(), identity: id, revision: found.etag, prefixes: properties.address_prefix.into_iter().chain(properties.address_prefixes).collect(), ready }))
    }

    async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        self.client.tag(&self.network_url(&spec.parent.id)?, "Merge", &json!({ owner: "subnet" }), request).await?;
        let body = json!({ "properties": { "addressPrefix": spec.prefix } });
        let operation = self.submit(&self.subnet_url(&spec.parent.id, owner)?, Some(&body), Revision::New, request).await?;
        outcome(owner, operation, async || self.read_subnet(spec, Lookup::Owner(owner)).await).await
    }

    async fn delete_subnet(&self, spec: &SubnetSpec<'_>, subnet: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.submit(&self.subnet_url(&spec.parent.id, &subnet.id)?, None, matching(subnet)?, request).await
    }

    async fn subnet_metadata(&self, spec: &SubnetSpec<'_>, owner: &str) -> Result<Option<String>, ProviderError> {
        let url = self.network_url(&spec.parent.id)?;
        let Some(network) = self.client.resource::<VirtualNetwork>(&url).await? else { return Ok(None) };
        if network.tag(owner) != Some("subnet") {
            return Ok(None);
        }
        let identity = network.properties.as_ref().and_then(|properties| properties.resource_guid.as_deref()).ok_or_else(|| missing(owner))?;
        identity.eq_ignore_ascii_case(&spec.parent.identity).ok_or_else(|| refused(owner, "the parent network has another identity"))?;
        self.subnet_url(&spec.parent.id, owner).map(|subnet| Some(canonical(&subnet)))
    }

    async fn forget_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<(), ProviderError> {
        if self.subnet_metadata(spec, owner).await?.is_none() {
            return Ok(());
        }
        let url = self.network_url(&spec.parent.id)?;
        let subnet = self.subnet_url(&spec.parent.id, owner)?;
        self.client.resource::<Subnet>(&subnet).await?.is_none().ok_or_else(|| refused(owner, "the subnet still exists"))?;
        match self.client.tag(&url, "Delete", &json!({ owner: "subnet" }), request).await {
            Err(error) if error.status().is_some_and(|status| status.as_u16() == 404) => Ok(()),
            outcome => outcome,
        }
    }

    // --- [CAPABILITIES]

    fn routes(&self, _: &Network, subnet: &Network, owner: &str) -> Arc<dyn RouteProvider> { Arc::new(SubnetRoutes { networks: self.clone(), subnet: subnet.id.clone(), owner: owner.to_owned() }) }

    fn peering(&self, name: &str, local: &Network, remote: (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> { Pair::of(name, (self, local), remote) }
}

impl Networks {
    fn network_url(&self, network: &str) -> Result<Url, ProviderError> { self.url("virtualNetworks", network, None) }

    fn subnet_url(&self, network: &str, subnet: &str) -> Result<Url, ProviderError> { self.url("virtualNetworks", network, Some(("subnets", subnet))) }

    fn url(&self, kind: &str, resource: &str, child: Option<(&str, &str)>) -> Result<Url, ProviderError> {
        let resource_name = ResourceId::parse(resource).map_or(resource, |id| id.name);
        let child_name = child.map(|(_, value)| ResourceId::parse(value).map_or(value, |id| id.name));
        let path = ["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", kind, resource_name];
        let parent = resource_url(&self.subscription, &path, NETWORK_API)?;
        let children = child.iter().map(|(child_kind, _)| *child_kind).chain(child_name);
        let url = resource_url(&self.subscription, &path.into_iter().chain(children).collect::<Vec<_>>(), NETWORK_API)?;
        let is_at = |id: &str, expected: &Url| !id.starts_with('/') || id.eq_ignore_ascii_case(expected.path());
        (is_at(resource, &parent) && child.is_none_or(|(_, id)| is_at(id, &url))).ok_or_else(|| refused(resource, "the resource is in another subscription, resource group or network"))?;
        Ok(url)
    }

    async fn submit(&self, url: &Url, body: Option<&Value>, revision: Revision<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.change("change the network resource", body.map_or(Method::Delete, |_| Method::Put), url, Some(revision), request, body).await
    }

    async fn subnet_reference(&self, url: &Url, field: &'static str, previous: Option<&str>, desired: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let mut body = self.client.get::<Value>(url.clone()).await?;
        let etag = body.get("etag").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| missing(url.path()))?;
        let properties = body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(url.path()))?;
        let current = properties.get(field).and_then(|reference| reference.get("id")).and_then(Value::as_str);
        let matches = |expected: Option<&str>| match (current, expected) {
            (Some(current), Some(expected)) => current.eq_ignore_ascii_case(expected),
            (None, None) => true,
            _ => false,
        };
        match () {
            () if matches(desired) => Ok(None),
            () if matches(previous) => {
                match desired {
                    Some(id) => drop(properties.insert(field.to_owned(), json!({ "id": id }))),
                    None => drop(properties.remove(field)),
                }
                self.submit(url, Some(&body), Revision::Match(&etag), request).await
            }
            () => Err(refused(url.path(), "the subnet association changed before the request")),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetwork {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    address_space: Option<AddressSpace>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddressSpace {
    #[serde(default)]
    address_prefixes: BTreeSet<IpNet>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subnet {
    provisioning_state: Option<PollerStatus>,
    address_prefix: Option<IpNet>,
    #[serde(default)]
    address_prefixes: Vec<IpNet>,
    route_table: Option<Reference>,
    network_security_group: Option<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn outcome<T>(resource: &str, operation: Option<Operation>, read: impl AsyncFnOnce() -> Result<Option<T>, ProviderError>) -> Result<Outcome<T>, ProviderError> {
    match operation {
        Some(operation) => Ok(Outcome::Pending { resource: resource.to_owned(), operation }),
        None => read().await.and_then(|found| found.ok_or_else(|| missing(resource))).map(Outcome::Ready).map_err(ProviderError::unconfirmed),
    }
}

fn canonical(url: &Url) -> String { url.path().to_ascii_lowercase() }

fn matching(network: &Network) -> Result<Revision<'_>, ProviderError> { network.revision.as_deref().map(Revision::Match).ok_or_else(|| missing(&network.id)) }

fn is_ready(resource: &str, state: Option<&PollerStatus>) -> Result<bool, ProviderError> {
    match state {
        Some(PollerStatus::Succeeded) => Ok(true),
        Some(state) if is_pending(state) => Ok(false),
        Some(_) => Err(refused(resource, "the provider reported an unhealthy provisioning state")),
        None => Err(missing(resource)),
    }
}

fn missing(resource: &str) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
