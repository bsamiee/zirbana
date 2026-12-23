use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use ipnet::IpNet;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Instance, Outcome, Receipt};
use crate::account::{Accounts, Provider};
use crate::azure::network::{Subnet, VirtualNetwork};
use crate::azure::{AzureOperation, NETWORK_API, Resource, ResourceManager, Revision, resource};
use crate::errors::{VendorsError, sdk};

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts, subscription: &str, group: &str, region: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, existing.unwrap_or(owner), None)?;
    network(manager, url, region, owner, existing.is_some()).await
}

pub(super) async fn create(
    accounts: &Accounts,
    subscription: &str,
    group: &str,
    region: &str,
    owner: &str,
    blocks: impl IntoIterator<Item = IpNet>,
    attempt: Uuid,
) -> Result<Outcome<Instance>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, owner, None)?;
    let body = json!({
        "location": region,
        "tags": { "owner": owner, "attempt": attempt },
        "properties": { "addressSpace": { "addressPrefixes": blocks.into_iter().map(|block| block.to_string()).collect::<Vec<_>>() } }
    });
    let submitted = submit(manager, url.clone(), &body, attempt).await?;
    match submitted {
        Some(operation) => Ok(pending(owner, operation)),
        None => network(manager, url, region, owner, false)
            .await
            .and_then(|found| found.ok_or_else(|| missing(owner)))
            .map(Outcome::Ready)
            .map_err(VendorsError::unconfirmed),
    }
}

async fn network(manager: &ResourceManager, url: Url, region: &str, owner: &str, adopted: bool) -> Result<Option<Instance>, VendorsError> {
    let expected = url.path().to_owned();
    manager
        .find::<Resource<VirtualNetwork>>(&url)
        .await?
        .map(|network| {
            let id = network.id.clone().filter(|id| id.eq_ignore_ascii_case(&expected)).ok_or_else(|| missing(owner))?;
            let properties = network.properties.as_ref().ok_or_else(|| missing(owner))?;
            let current_owner = owned_by(&network);
            (adopted || current_owner == Some(owner)).ok_or_else(|| refuse(owner, "the matching name belongs to a different owner"))?;
            network.location.is_some_and(|current| current.eq_ignore_ascii_case(region)).ok_or_else(|| refuse(owner, "the virtual network belongs to another region"))?;
            let ready = ready(owner, properties.provisioning_state.clone())?;
            let identity = properties.resource_guid.clone().ok_or_else(|| missing(owner))?;
            let prefixes = properties
                .address_space
                .as_ref()
                .ok_or_else(|| missing(owner))?
                .address_prefixes
                .iter()
                .map(|range| range.parse())
                .collect::<Result<_, _>>()
                .map_err(sdk(Provider::Azure, "decode virtual network prefixes"))?;
            Ok(Instance { id, identity, revision: network.etag, prefixes, ready })
        })
        .transpose()
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts, subscription: &str, group: &str, parent: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, parent, Some(existing.unwrap_or(owner)))?;
    segment(manager, url, owner).await
}

pub(super) async fn create_subnet(accounts: &Accounts, subscription: &str, group: &str, parent: &str, owner: &str, block: IpNet, attempt: Uuid) -> Result<Outcome<Instance>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = target(subscription, group, parent, Some(owner))?;
    let body = json!({ "properties": { "addressPrefix": block.to_string() } });
    let submitted = submit(manager, url.clone(), &body, attempt).await?;
    match submitted {
        Some(operation) => Ok(pending(owner, operation)),
        None => segment(manager, url, owner)
            .await
            .and_then(|found| found.ok_or_else(|| missing(owner)))
            .map(Outcome::Ready)
            .map_err(VendorsError::unconfirmed),
    }
}

async fn segment(manager: &ResourceManager, url: Url, owner: &str) -> Result<Option<Instance>, VendorsError> {
    let expected = url.path().to_owned();
    manager
        .find::<Resource<Subnet>>(&url)
        .await?
        .map(|subnet| {
            let id = subnet.id.filter(|id| id.eq_ignore_ascii_case(&expected)).ok_or_else(|| missing(owner))?;
            let properties = subnet.properties.ok_or_else(|| missing(owner))?;
            let prefixes = properties
                .address_prefix
                .into_iter()
                .chain(properties.address_prefixes)
                .map(|range| range.parse())
                .collect::<Result<_, _>>()
                .map_err(sdk(Provider::Azure, "decode subnet prefixes"))?;
            Ok(Instance { id: id.clone(), identity: id, revision: subnet.etag, prefixes, ready: ready(owner, properties.provisioning_state)? })
        })
        .transpose()
}

pub(super) async fn retire(accounts: &Accounts, subscription: &str, group: &str, current: &Instance, parent: &str, subnet: bool, attempt: Uuid) -> Result<Option<Receipt>, VendorsError> {
    let manager = accounts.azure(&current.id).await?;
    let url = target(subscription, group, parent, subnet.then_some(current.id.as_str()))?;
    let etag = current.revision.as_deref().ok_or_else(|| missing(&current.id))?;
    let action = if subnet { "retire the owned subnet" } else { "retire the owned virtual network" };
    let response = manager.mutate(action, Method::Delete, &url, Some(Revision::Match(etag)), Some(attempt), None::<&Value>).await?;
    AzureOperation::from_response(&url, &response).map(|operation| operation.map(Receipt::Azure)).map_err(VendorsError::unconfirmed)
}

// --- [TRANSPORT] -----------------------------------------------------------------------

fn target(subscription: &str, group: &str, network: &str, subnet: Option<&str>) -> Result<Url, VendorsError> {
    let network_name = name(network);
    let subnet_name = subnet.map(name);
    let mut path = vec!["resourceGroups", group, "providers", "Microsoft.Network", "virtualNetworks", network_name];
    path.extend(subnet_name.into_iter().flat_map(|name| ["subnets", name]));
    let url = resource(subscription, &path, NETWORK_API)?;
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

async fn submit(manager: &ResourceManager, url: Url, body: &impl Serialize, attempt: Uuid) -> Result<Option<AzureOperation>, VendorsError> {
    let response = manager.mutate("submit the network operation", Method::Put, &url, Some(Revision::New), Some(attempt), Some(body)).await?;
    AzureOperation::from_response(&url, &response).map_err(VendorsError::unconfirmed)
}

fn ready(owner: &str, state: Option<PollerStatus>) -> Result<bool, VendorsError> {
    match state {
        Some(PollerStatus::Succeeded) => Ok(true),
        Some(PollerStatus::InProgress) => Ok(false),
        Some(PollerStatus::UnknownValue(state))
            if ["Accepted", "Creating", "Updating", "Deleting", "NotStarted", "Running"].into_iter().any(|pending| state.eq_ignore_ascii_case(pending)) =>
            Ok(false),
        Some(_) => Err(refuse(owner, "the provider reported an unhealthy provisioning state")),
        None => Err(missing(owner)),
    }
}

fn owned_by<P>(resource: &Resource<P>) -> Option<&str> { resource.tag("owner").or_else(|| resource.tag("zirbana-vendors")) }

fn missing(resource: &str) -> VendorsError { VendorsError::Incomplete { provider: Provider::Azure, resource: resource.to_owned() } }

fn refuse(resource: &str, reason: &'static str) -> VendorsError { VendorsError::Configuration { provider: Provider::Azure, resource: resource.to_owned(), reason } }

fn pending<T>(resource: &str, operation: AzureOperation) -> Outcome<T> { Receipt::Azure(operation).pending(resource) }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod routes;
