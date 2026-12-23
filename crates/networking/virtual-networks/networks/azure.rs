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
use zirbana_accounts::azure::{Client, NETWORK_API, Reference, Resource, Revision, is_pending, resource_url};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Lookup, Network, NetworkProvider, NetworkSpec, SubnetSpec};
use crate::internet_access::{IngressRule, InternetAccess};
use crate::outcome::Outcome;
use crate::peerings::{Pair, PeeringProvider};
use crate::routes::RouteProvider;
use crate::routes::azure::SubnetRoutes;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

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

    fn repeats_creation(&self) -> bool { true }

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
        Outcome::of(PROVIDER, owner, operation, async || self.read(Lookup::Owner(owner)).await).await
    }

    async fn delete(&self, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.submit(&self.network_url(&network.id)?, None, matching(network)?, request).await }

    // --- [SUBNETS]

    async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let url = self.subnet_url(&spec.parent.id, subject)?;
        let Some(found) = self.client.resource::<Subnet>(&url).await? else { return Ok(None) };
        if let Lookup::Owner(owner) = lookup {
            let network = self.client.get::<Resource<VirtualNetwork>>(self.network_url(&spec.parent.id)?).await?;
            network.tag(owner).ok_or_else(|| refused(owner, "the subnet with the matching name has another owner"))?;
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
        Outcome::of(PROVIDER, owner, operation, async || self.read_subnet(spec, Lookup::Owner(owner)).await).await
    }

    async fn delete_subnet(&self, spec: &SubnetSpec<'_>, subnet: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.submit(&self.subnet_url(&spec.parent.id, &subnet.id)?, None, matching(subnet)?, request).await
    }

    async fn forget_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<(), ProviderError> {
        match self.client.tag(&self.network_url(&spec.parent.id)?, "Delete", &json!({ owner: "subnet" }), request).await {
            Err(error) if error.status().is_some_and(|status| status.as_u16() == 404) => Ok(()),
            outcome => outcome,
        }
    }

    // --- [CAPABILITIES]

    async fn internet_access(&self, network: &Network, _: &NetworkSpec, owner: &str) -> Result<Option<InternetAccess>, ProviderError> { self.read_internet_access(network, owner).await.map(Some) }

    async fn open(&self, network: &Network, _: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.admit(network, ingress, owner, request).await
    }

    async fn close(&self, _: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.remove_security_group(owner, request).await }

    fn routes(&self, _: &Network, subnet: &Network, owner: &str) -> Arc<dyn RouteProvider> { Arc::new(SubnetRoutes { networks: self.clone(), subnet: subnet.id.clone(), owner: owner.to_owned() }) }

    fn peering(&self, name: &str, local: &Network, (remote, network): (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> {
        let sides = [(self.clone(), local.clone()), (remote.downcast_ref::<Self>()?.clone(), network.clone())];
        Some(Arc::new(Pair { sides, name: name.to_owned() }))
    }
}

impl Networks {
    pub(crate) fn network_url(&self, network: &str) -> Result<Url, ProviderError> { self.url("virtualNetworks", network, None) }

    pub(crate) fn subnet_url(&self, network: &str, subnet: &str) -> Result<Url, ProviderError> { self.url("virtualNetworks", network, Some(("subnets", subnet))) }

    pub(crate) fn url(&self, kind: &str, resource: &str, child: Option<(&str, &str)>) -> Result<Url, ProviderError> {
        let name = |id: &'_ str| id.rsplit('/').next().unwrap_or_default().to_owned();
        let (resource_name, child_name) = (name(resource), child.map(|(_, id)| name(id)));
        let path = ["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", kind, &resource_name];
        let parent = resource_url(&self.subscription, &path, NETWORK_API)?;
        let children = child.iter().map(|(child_kind, _)| *child_kind).chain(child_name.as_deref());
        let url = resource_url(&self.subscription, &path.into_iter().chain(children).collect::<Vec<_>>(), NETWORK_API)?;
        let is_at = |id: &str, expected: &Url| !id.starts_with('/') || id.eq_ignore_ascii_case(expected.path());
        (is_at(resource, &parent) && child.is_none_or(|(_, id)| is_at(id, &url))).ok_or_else(|| refused(resource, "the resource is in another subscription, resource group or network"))?;
        Ok(url)
    }

    pub(crate) async fn submit(&self, url: &Url, body: Option<&Value>, revision: Revision<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.change("change the network resource", body.map_or(Method::Delete, |_| Method::Put), url, Some(revision), request, body).await
    }

    pub(crate) async fn edit(&self, url: &Url, request: Uuid, change: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Result<Option<Operation>, ProviderError> {
        let mut body = self.client.get::<Value>(url.clone()).await?;
        let etag = body.get("etag").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| missing(url.path()))?;
        change(body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(url.path()))?);
        self.submit(url, Some(&body), Revision::Match(&etag), request).await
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
pub(crate) struct Subnet {
    pub provisioning_state: Option<PollerStatus>,
    address_prefix: Option<IpNet>,
    #[serde(default)]
    address_prefixes: Vec<IpNet>,
    pub route_table: Option<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn canonical(url: &Url) -> String { url.path().to_ascii_lowercase() }

fn matching(network: &Network) -> Result<Revision<'_>, ProviderError> { network.revision.as_deref().map(Revision::Match).ok_or_else(|| missing(&network.id)) }

pub(crate) fn is_ready(resource: &str, state: Option<&PollerStatus>) -> Result<bool, ProviderError> {
    match state {
        Some(PollerStatus::Succeeded) => Ok(true),
        Some(state) if is_pending(state) => Ok(false),
        Some(_) => Err(refused(resource, "the provider reported an unhealthy provisioning state")),
        None => Err(missing(resource)),
    }
}

pub(crate) fn missing(resource: &str) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

pub(crate) fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
