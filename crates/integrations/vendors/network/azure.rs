use azure_core::http::headers::HeaderName;
use azure_core::http::{Method, Request, StatusCode, Url};
use azure_mgmt_network::models::{AddressSpace, ProvisioningState, Resource, Subnet, SubnetPropertiesFormat, VirtualNetwork, VirtualNetworkPropertiesFormat};
use ipnet::IpNet;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{Error, Instance};
use crate::azure::{Operation, ResourceManager, resource};
use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, sdk};

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts<'_>, subscription: &str, group: &str, region: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, existing.unwrap_or(owner), None)?;
    network(manager, url, region, owner, existing.is_some()).await
}

pub(super) async fn create(accounts: &Accounts<'_>, subscription: &str, group: &str, region: &str, owner: &str, blocks: impl IntoIterator<Item = IpNet>) -> Result<Instance, Error> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, owner, None)?;
    let address_space = AddressSpace { address_prefixes: blocks.into_iter().map(|block| block.to_string()).collect() };
    let body = VirtualNetwork {
        resource: Resource {
            location: Some(region.to_owned()),
            tags: Some(serde_json::to_value([(env!("CARGO_PKG_NAME"), owner)].into_iter().collect::<std::collections::BTreeMap<_, _>>()).map_err(sdk(Provider::Azure, "encode network tags"))?),
            ..Resource::default()
        },
        properties: Some(VirtualNetworkPropertiesFormat { address_space: Some(address_space), ..VirtualNetworkPropertiesFormat::default() }),
        ..VirtualNetwork::default()
    };
    let submitted = submit(manager, url.clone(), &body).await?;
    network(manager, url, region, owner, false).await?.ok_or_else(|| submitted.map_or_else(|| missing(owner), |operation| pending(owner, operation)))
}

async fn network(manager: &ResourceManager, url: Url, region: &str, owner: &str, adopted: bool) -> Result<Option<Instance>, Error> {
    let expected = url.path().to_owned();
    read::<VirtualNetwork>(manager, url)
        .await?
        .map(|network| {
            let id = network.resource.id.filter(|id| id.eq_ignore_ascii_case(&expected)).ok_or_else(|| missing(owner))?;
            let properties = network.properties.ok_or_else(|| missing(owner))?;
            let tags = network.resource.tags;
            let current_owner = tags.as_ref().and_then(|tags| tags.get(env!("CARGO_PKG_NAME"))).and_then(serde_json::Value::as_str);
            (adopted || current_owner == Some(owner)).ok_or_else(|| refuse(owner, "the matching name belongs to a different owner"))?;
            network.resource.location.is_some_and(|current| current.eq_ignore_ascii_case(region)).ok_or_else(|| refuse(owner, "the virtual network belongs to another region"))?;
            let ready = ready(owner, properties.provisioning_state)?;
            let identity = properties.resource_guid.ok_or_else(|| missing(owner))?;
            let prefixes = properties
                .address_space
                .ok_or_else(|| missing(owner))?
                .address_prefixes
                .iter()
                .map(|range| range.parse())
                .collect::<Result<_, _>>()
                .map_err(sdk(Provider::Azure, "decode virtual network prefixes"))?;
            Ok(Instance { id, identity, prefixes, ready })
        })
        .transpose()
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts<'_>, subscription: &str, group: &str, parent: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, parent, Some(existing.unwrap_or(owner)))?;
    segment(manager, url, owner).await
}

pub(super) async fn create_subnet(accounts: &Accounts<'_>, subscription: &str, group: &str, parent: &str, owner: &str, block: IpNet) -> Result<Instance, Error> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, parent, Some(owner))?;
    let body = Subnet { properties: Some(SubnetPropertiesFormat { address_prefix: Some(block.to_string()), ..SubnetPropertiesFormat::default() }), ..Subnet::default() };
    let submitted = submit(manager, url.clone(), &body).await?;
    segment(manager, url, owner).await?.ok_or_else(|| submitted.map_or_else(|| missing(owner), |operation| pending(owner, operation)))
}

async fn segment(manager: &ResourceManager, url: Url, owner: &str) -> Result<Option<Instance>, Error> {
    let expected = url.path().to_owned();
    read::<Subnet>(manager, url)
        .await?
        .map(|subnet| {
            let id = subnet.sub_resource.id.filter(|id| id.eq_ignore_ascii_case(&expected)).ok_or_else(|| missing(owner))?;
            let properties = subnet.properties.ok_or_else(|| missing(owner))?;
            let prefixes = properties
                .address_prefix
                .into_iter()
                .chain(properties.address_prefixes)
                .map(|range| range.parse())
                .collect::<Result<_, _>>()
                .map_err(sdk(Provider::Azure, "decode subnet prefixes"))?;
            Ok(Instance { identity: id.clone(), id, prefixes, ready: ready(owner, properties.provisioning_state)? })
        })
        .transpose()
}

// --- [TRANSPORT] -----------------------------------------------------------------------

fn target(subscription: &str, group: &str, network: &str, subnet: Option<&str>) -> Result<Url, Error> {
    let network_name = name(network);
    let subnet_name = subnet.map(name);
    let mut path = vec!["resourceGroups", group, "providers", "Microsoft.Network", "virtualNetworks", network_name];
    path.extend(subnet_name.into_iter().flat_map(|name| ["subnets", name]));
    let url = resource(subscription, &path, "2026-03-01")?;
    let scope = url.path();
    let parent = subnet_name.map_or(scope, |_| scope.rsplitn(3, '/').nth(2).unwrap_or(scope));
    let valid = |id: &str, expected: &str| match id {
        "" | "." | ".." => false,
        id if id.starts_with('/') => id.eq_ignore_ascii_case(expected),
        id => !id.contains('/'),
    };
    (valid(network, parent) && subnet.is_none_or(|subnet| valid(subnet, scope)))
        .then_some(url)
        .ok_or_else(|| refuse(subnet.unwrap_or(network), "the resource ID is outside the selected subscription, group or parent"))
}

fn name(resource: &str) -> &str { resource.rsplit('/').next().unwrap_or(resource) }

async fn submit(manager: &ResourceManager, url: Url, body: &impl Serialize) -> Result<Option<Operation>, Error> {
    let mut request = Request::new(url.clone(), Method::Put);
    request.set_json(body).map_err(sdk(Provider::Azure, "encode network operation"))?;
    request.insert_header(HeaderName::from_static("if-none-match"), "*");
    let response = manager.send(request).await.map_err(sdk(Provider::Azure, "submit the network operation"))?;
    Operation::from_response(&url, &response).map_err(Error::from)
}

async fn read<T: DeserializeOwned>(manager: &ResourceManager, url: Url) -> Result<Option<T>, Error> {
    match manager.get(url).await {
        Ok(value) => Ok(Some(value)),
        Err(VendorsError::Sdk { source, .. }) if source.downcast_ref::<azure_core::Error>().and_then(azure_core::Error::http_status) == Some(StatusCode::NotFound) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn ready(owner: &str, state: Option<ProvisioningState>) -> Result<bool, Error> {
    match state {
        Some(ProvisioningState::Succeeded) => Ok(true),
        Some(ProvisioningState::Updating) => Ok(false),
        Some(ProvisioningState::UnknownValue(state)) if state == "Creating" => Ok(false),
        Some(_) => Err(refuse(owner, "the provider reported an unhealthy provisioning state")),
        None => Err(missing(owner)),
    }
}

fn missing(resource: &str) -> Error { Error::Incomplete { provider: Provider::Azure, resource: resource.to_owned() } }

fn refuse(resource: &str, reason: &'static str) -> Error { Error::Configuration { provider: Provider::Azure, resource: resource.to_owned(), reason } }

fn pending(resource: &str, operation: Operation) -> Error {
    Error::Submitted {
        resource: resource.to_owned(),
        provider: Provider::Azure,
        receipt: match operation {
            Operation::Location(url) | Operation::Status(url) | Operation::Resource(url) => url,
        },
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod routes;
