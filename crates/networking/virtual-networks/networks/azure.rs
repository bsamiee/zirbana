use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, NETWORK_API, Reference, Resource, Revision, is_pending, resource_url};
use zirbana_accounts::{Progress, Provider, ProviderError, azure};

use super::{Lookup, Network, NetworkSpec, SubnetSpec};
use crate::operations::{Operation, Outcome, foreign};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const TAGS_API: &str = "2021-04-01";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub subscription: String,
    pub resource_group: String,
    pub region: String,
}

impl Networks {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let held: &azure::Operation = operation.try_into()?;
        held.is_within(&self.subscription, Some(&self.resource_group)).ok_or_else(|| foreign(PROVIDER, operation))?;
        Progress::from_operation(held.is_finished(&self.client).await)
    }

    // --- [NETWORKS]

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let url = self.url(subject, None)?;
        self.client
            .find::<Resource<VirtualNetwork>>(&url)
            .await?
            .map(|network| {
                let id = network.id.clone().filter(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| missing(subject))?;
                let properties = network.properties.as_ref().ok_or_else(|| missing(subject))?;
                match lookup {
                    Lookup::Owner(owner) if network.tag("owner") != Some(owner) => Err(refused(owner, "the matching name belongs to a different owner")),
                    Lookup::Id(_) | Lookup::Owner(_) => Ok(()),
                }?;
                network.location.as_ref().is_some_and(|region| region.eq_ignore_ascii_case(&self.region)).ok_or_else(|| refused(subject, "the virtual network belongs to another region"))?;
                let ready = is_ready(subject, properties.provisioning_state.as_ref())?;
                let identity = properties.resource_guid.clone().ok_or_else(|| missing(subject))?;
                let ranges = &properties.address_space.as_ref().ok_or_else(|| missing(subject))?.address_prefixes;
                let prefixes = ranges.iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode virtual network prefixes"))?;
                Ok(Network { id, identity, revision: network.etag, prefixes, ready })
            })
            .transpose()
    }

    pub async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = json!({
            "location": self.region,
            "tags": { "owner": owner, "request": request },
            "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } }
        });
        match submit(&self.client, &self.url(owner, None)?, Some(&body), Revision::New, request).await? {
            Some(operation) => Ok(Outcome::pending(owner, operation)),
            None => self.read(Lookup::Owner(owner)).await.and_then(|found| found.ok_or_else(|| missing(owner))).map(Outcome::Ready).map_err(ProviderError::unconfirmed),
        }
    }

    pub(super) async fn delete(&self, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let etag = network.revision.as_deref().ok_or_else(|| missing(&network.id))?;
        submit(&self.client, &self.url(&network.id, None)?, None, Revision::Match(etag), request).await
    }

    // --- [SUBNETS]

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let url = self.url(&spec.parent.id, Some(subject))?;
        let found = self.client.find::<Resource<Subnet>>(&url).await?;
        if let (Some(_), Lookup::Owner(owner)) = (&found, lookup) {
            let network = self.client.get::<Resource<VirtualNetwork>>(self.url(&spec.parent.id, None)?).await?;
            network.tag(owner).ok_or_else(|| refused(owner, "the matching subnet name belongs to a different owner"))?;
        }
        found
            .map(|subnet| {
                let id = subnet.id.filter(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| missing(subject))?;
                let properties = subnet.properties.ok_or_else(|| missing(subject))?;
                let ready = is_ready(subject, properties.provisioning_state.as_ref())?;
                let prefixes = properties
                    .address_prefix
                    .into_iter()
                    .chain(properties.address_prefixes)
                    .map(|range| range.parse())
                    .collect::<Result<_, _>>()
                    .map_err(ProviderError::sdk(PROVIDER, "decode subnet prefixes"))?;
                Ok(Network { id: id.clone(), identity: id, revision: subnet.etag, prefixes, ready })
            })
            .transpose()
    }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        self.tag_subnet(&spec.parent.id, owner, "Merge").await?;
        let body = json!({ "properties": { "addressPrefix": spec.prefix } });
        match submit(&self.client, &self.url(&spec.parent.id, Some(owner))?, Some(&body), Revision::New, request).await? {
            Some(operation) => Ok(Outcome::pending(owner, operation)),
            None => self.read_subnet(spec, Lookup::Owner(owner)).await.and_then(|found| found.ok_or_else(|| missing(owner))).map(Outcome::Ready).map_err(ProviderError::unconfirmed),
        }
    }

    pub(super) async fn delete_subnet(&self, spec: &SubnetSpec<'_>, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let etag = network.revision.as_deref().ok_or_else(|| missing(&network.id))?;
        submit(&self.client, &self.url(&spec.parent.id, Some(&network.id))?, None, Revision::Match(etag), request).await
    }

    pub(super) async fn untag_subnet(&self, network: &str, owner: &str) -> Result<(), ProviderError> {
        match self.tag_subnet(network, owner, "Delete").await {
            Err(error) if error.status().is_some_and(|status| status.as_u16() == u16::from(StatusCode::NotFound)) => Ok(()),
            outcome => outcome,
        }
    }

    async fn tag_subnet(&self, network: &str, owner: &str, operation: &'static str) -> Result<(), ProviderError> {
        let mut url = self.url(network, None)?;
        url.path_segments_mut().map_err(|()| missing(network))?.extend(["providers", "Microsoft.Resources", "tags", "default"]);
        url.query_pairs_mut().clear().append_pair("api-version", TAGS_API);
        let body = json!({ "operation": operation, "properties": { "tags": { owner: "subnet" } } });
        self.client.mutate("tag the network of a subnet", Method::Patch, &url, None, None, Some(&body)).await.map(drop)
    }

    pub(crate) fn url(&self, network: &str, subnet: Option<&str>) -> Result<Url, ProviderError> {
        let subnet_name = subnet.map(name);
        let path = ["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", "virtualNetworks", name(network)];
        let path = path.into_iter().chain(subnet_name.into_iter().flat_map(|name| ["subnets", name])).collect::<Vec<_>>();
        let url = resource_url(&self.subscription, &path, NETWORK_API)?;
        let scope = url.path();
        let parent = subnet_name.map_or(scope, |_| scope.rsplitn(3, '/').nth(2).unwrap_or(scope));
        let is_inside = |id: &str, expected: &str| match id {
            "" | "." | ".." => false,
            id if id.starts_with('/') => id.eq_ignore_ascii_case(expected),
            id => !id.contains('/'),
        };
        (is_inside(network, parent) && subnet.is_none_or(|subnet| is_inside(subnet, scope)))
            .ok_or_else(|| refused(subnet.unwrap_or(network), "the resource ID is outside the selected subscription, group or parent"))?;
        Ok(url)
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
    address_prefixes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Subnet {
    pub(crate) provisioning_state: Option<PollerStatus>,
    address_prefix: Option<String>,
    #[serde(default)]
    address_prefixes: Vec<String>,
    pub(crate) route_table: Option<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check_ranges(spec: &NetworkSpec) -> Result<(), ProviderError> {
    if spec.prefixes.is_empty() { Err(ProviderError::configuration(PROVIDER, "a virtual network", "creation requires an address range")) } else { Ok(()) }
}

fn name(resource: &str) -> &str { resource.rsplit('/').next().unwrap_or(resource) }

pub(crate) async fn submit(client: &Client, url: &Url, body: Option<&Value>, revision: Revision<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let method = body.map_or(Method::Delete, |_| Method::Put);
    let answer = client.mutate("change the network resource", method, url, Some(revision), Some(request), body).await?;
    azure::Operation::from_response(url, &answer).map(|operation| operation.map(Operation::Azure)).map_err(ProviderError::unconfirmed)
}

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
