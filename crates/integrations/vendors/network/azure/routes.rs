use core::net::IpAddr;
use std::collections::BTreeSet;

use azure_core::http::{Method, Url};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{missing, owned_by, pending, ready, refuse};
use crate::account::{Accounts, Provider};
use crate::azure::network::{NetworkInterface, Route, Subnet};
use crate::azure::{AzureOperation, COMPUTE_API, NETWORK_API, Resource, ResourceManager, Revision, arm, compute, resource};
use crate::error::{VendorsError, sdk};
use crate::network::{CloudRoute, NextHop, Outcome, RouteTable, TableAttachment, TableIdentity, VirtualMachine, route_name};

// --- [OBSERVATIONS] --------------------------------------------------------------------

pub(crate) async fn observe(accounts: &Accounts, subscription: &str, group: &str, region: &str, subnet: &str, owner: &str) -> Result<RouteTable, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let endpoint = table_url(subscription, group, owner, None)?;
    let network = subnet_url(subscription, group, subnet)?;
    let (table, segment) = tokio::join!(manager.find::<Resource<crate::azure::network::RouteTable>>(&endpoint), manager.find::<Resource<Subnet>>(&network));
    let table = table?;
    let recorded_table = table.as_ref().map(|table| table_identity(table, &endpoint, region, owner)).transpose()?;
    let attached = segment?.as_ref().map(attachment).transpose()?.flatten();
    let routes = table.into_iter().filter_map(|table| table.properties).flat_map(|properties| properties.routes.into_iter()).map(|route| route_row(route, owner)).collect::<Result<_, _>>()?;
    Ok(RouteTable { managed: recorded_table, attached, routes, inherited: BTreeSet::new() })
}

fn table_identity(table: &Resource<crate::azure::network::RouteTable>, url: &Url, region: &str, owner: &str) -> Result<TableIdentity, VendorsError> {
    let authorized = owned_by(table) == Some(owner);
    authorized.ok_or_else(|| refuse(owner, "the route table name belongs to another account owner"))?;
    (table.location.as_deref().is_some_and(|actual| actual.eq_ignore_ascii_case(region))).ok_or_else(|| refuse(owner, "the route table belongs to another region"))?;
    let id = table.id.as_ref().filter(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| missing(owner))?.clone();
    let properties = table.properties.as_ref().ok_or_else(|| missing(owner))?;
    let identity = properties.resource_guid.as_ref().ok_or_else(|| missing(owner))?.clone();
    let ready = ready(owner, properties.provisioning_state.clone())?;
    Ok(TableIdentity { id, identity, ready })
}

fn attachment(subnet: &Resource<Subnet>) -> Result<Option<TableAttachment>, VendorsError> {
    let id = subnet.id.as_ref().ok_or_else(|| missing("subnet"))?;
    let properties = subnet.properties.as_ref().ok_or_else(|| missing(id))?;
    let Some(referenced) = &properties.route_table else { return Ok(None) };
    let table = referenced.id.as_ref().ok_or_else(|| missing(id))?.clone();
    let ready = ready(id, properties.provisioning_state.clone())?;
    let identity = format!("{id}:{table}");
    Ok(Some(TableAttachment { table, identity, ready }))
}

fn route_row(route: Resource<Route>, owner: &str) -> Result<CloudRoute, VendorsError> {
    let id = route.id.ok_or_else(|| missing(owner))?;
    let properties = route.properties.ok_or_else(|| missing(&id))?;
    let destination = properties.address_prefix.ok_or_else(|| missing(&id))?.parse().map_err(sdk(Provider::Azure, "decode a subnet route CIDR"))?;
    let next_hop = match (properties.next_hop_type.as_deref(), properties.next_hop_ip_address) {
        (Some("VirtualAppliance"), Some(address)) => Some(NextHop::Address(address.parse().map_err(sdk(Provider::Azure, "decode a virtual appliance address"))?)),
        _ => None,
    };
    let managed = route.name.as_deref() == Some(route_name(owner, destination).as_str());
    let ready = ready(&id, properties.provisioning_state)?;
    Ok(CloudRoute { destination, id: id.clone(), identity: id, version: route.etag, next_hop, managed, ready })
}

// --- [TABLES] --------------------------------------------------------------------------

pub(crate) async fn create_table(accounts: &Accounts, subscription: &str, group: &str, region: &str, owner: &str, attempt: Uuid) -> Result<Outcome<TableIdentity>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = table_url(subscription, group, owner, None)?;
    let body = json!({ "location": region, "tags": { "owner": owner, "attempt": attempt } });
    let submitted = super::submit(manager, url.clone(), &body, attempt).await?;
    match submitted {
        Some(operation) => Ok(pending(owner, operation)),
        None => {
            let table = manager.find::<Resource<crate::azure::network::RouteTable>>(&url).await?.ok_or_else(|| missing(owner).unconfirmed())?;
            table_identity(&table, &url, region, owner).map(Outcome::Ready)
        }
    }
}

pub(crate) async fn attach_table(
    accounts: &Accounts,
    (subscription, group, region): (&str, &str, &str),
    subnet: &str,
    owner: &str,
    target: &TableIdentity,
    attempt: Uuid,
) -> Result<Outcome<TableAttachment>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let scope = table_url(subscription, group, owner, None)?;
    let current_table = manager.find::<Resource<crate::azure::network::RouteTable>>(&scope).await?.ok_or_else(|| missing(owner))?;
    let selected = table_identity(&current_table, &scope, region, owner)?;
    (&selected == target && selected.ready).ok_or_else(|| refuse(owner, "the managed table identity or readiness changed"))?;
    current_table
        .properties
        .as_ref()
        .is_some_and(|properties| properties.subnets.iter().all(|item| item.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(subnet))))
        .ok_or_else(|| refuse(owner, "the table has associations to other subnets"))?;
    let url = subnet_url(subscription, group, subnet)?;
    let before = manager.find::<Value>(&url).await?.ok_or_else(|| missing(subnet))?;
    let typed = Resource::<Subnet>::deserialize(&before).map_err(sdk(Provider::Azure, "decode the updated subnet"))?;
    match attachment(&typed)? {
        Some(held) if held.table.eq_ignore_ascii_case(&target.id) => return Ok(Outcome::Ready(held)),
        Some(_) => return Err(refuse(subnet, "the subnet already has another route table")),
        None => {}
    }
    let version = typed.etag.as_deref().ok_or_else(|| missing(subnet))?;
    let mut body = before;
    let properties = body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(subnet))?;
    properties.insert("routeTable".to_owned(), json!({ "id": target.id }));
    let submitted = conditional(manager, url.clone(), Some(&body), Some(version), attempt).await?;
    match submitted {
        Some(operation) => Ok(pending(subnet, operation)),
        None => manager.find::<Resource<Subnet>>(&url).await?.as_ref().map(attachment).transpose()?.flatten().map(Outcome::Ready).ok_or_else(|| missing(subnet).unconfirmed()),
    }
}

pub(crate) async fn detach_table(
    accounts: &Accounts,
    (subscription, group, region): (&str, &str, &str),
    subnet: &str,
    owner: &str,
    expected: &TableAttachment,
    attempt: Uuid,
) -> Result<Option<super::Receipt>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = subnet_url(subscription, group, subnet)?;
    let Some(mut body) = manager.find::<Value>(&url).await? else { return Ok(None) };
    let attached = Resource::<Subnet>::deserialize(&body).map_err(sdk(Provider::Azure, "decode the subnet before detaching its route table"))?;
    let Some(current) = attachment(&attached)? else { return Ok(None) };
    let scope = table_url(subscription, group, owner, None)?;
    let current_table = manager.find::<Resource<crate::azure::network::RouteTable>>(&scope).await?.ok_or_else(|| missing(owner))?;
    let table = table_identity(&current_table, &scope, region, owner)?;
    (current == *expected && table.id.eq_ignore_ascii_case(&current.table)).then_some(()).ok_or_else(|| refuse(owner, "the route table attachment changed"))?;
    let revision = attached.etag.as_deref().ok_or_else(|| missing(owner))?;
    body.pointer_mut("/properties").and_then(Value::as_object_mut).ok_or_else(|| missing(owner))?.remove("routeTable");
    conditional(manager, url, Some(&body), Some(revision), attempt).await.map(|result| result.map(super::Receipt::Azure))
}

pub(crate) async fn retire_table(
    accounts: &Accounts,
    subscription: &str,
    group: &str,
    region: &str,
    owner: &str,
    expected: &TableIdentity,
    attempt: Uuid,
) -> Result<Option<super::Receipt>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let url = table_url(subscription, group, owner, None)?;
    let Some(current) = manager.find::<Resource<crate::azure::network::RouteTable>>(&url).await? else { return Ok(None) };
    let held = table_identity(&current, &url, region, owner)?;
    (held == *expected && current.properties.as_ref().is_some_and(|properties| properties.subnets.is_empty()))
        .then_some(())
        .ok_or_else(|| refuse(owner, "the managed route table changed or remains attached"))?;
    let revision = current.etag.as_deref().ok_or_else(|| missing(owner))?;
    conditional(manager, url, None, Some(revision), attempt).await.map(|result| result.map(super::Receipt::Azure))
}

// --- [NEXT HOPS] -----------------------------------------------------------------------

pub(crate) async fn next_hop(accounts: &Accounts, subscription: &str, parent: &str, subnet: &str, prefix: IpNet, machine: VirtualMachine<'_>) -> Result<NextHop, VendorsError> {
    let manager = accounts.azure(machine.reference).await?;
    subnet.rsplit_once("/subnets/").is_some_and(|(vpc, _)| vpc.eq_ignore_ascii_case(parent)).ok_or_else(|| refuse(subnet, "the gateway must be in the selected virtual network"))?;
    let url = arm(subscription, machine.reference, "Microsoft.Compute", "virtualMachines", COMPUTE_API)?;
    let info: Resource<compute::VirtualMachine> = manager.get(url).await?;
    let properties = info.properties.ok_or_else(|| missing(machine.reference))?;
    (properties.vm_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(machine.identity))).ok_or_else(|| refuse(machine.reference, "the virtual machine changed since its recorded allocation"))?;
    let interfaces = properties.network_profile.into_iter().flat_map(|profile| profile.network_interfaces);
    let interfaces = futures::future::join_all(interfaces.map(async |interface| {
        let id = interface.id.ok_or_else(|| missing(machine.reference))?;
        let endpoint = arm(subscription, &id, "Microsoft.Network", "networkInterfaces", NETWORK_API)?;
        let held: Resource<NetworkInterface> = manager.get(endpoint).await?;
        held.properties.ok_or_else(|| missing(&id))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let reachable = interfaces
        .into_iter()
        .filter(|interface| interface.enable_ip_forwarding == Some(true))
        .flat_map(|interface| interface.ip_configurations)
        .filter_map(|row| row.properties)
        .filter(|config| config.primary != Some(false))
        .filter(|config| config.subnet.as_ref().and_then(|network| network.id.as_deref()).is_some_and(|id| id.eq_ignore_ascii_case(subnet)))
        .filter_map(|config| config.private_ip_address)
        .map(|ip| ip.parse::<IpAddr>().map_err(sdk(Provider::Azure, "decode the gateway's subnet addresses")))
        .collect::<Result<BTreeSet<_>, _>>()?
        .into_iter()
        .filter(|ip| prefix.contains(ip));
    reachable.exactly_one().map(NextHop::Address).map_err(|_| refuse(machine.reference, "one forwarding-enabled interface address is required in the selected subnet"))
}

// --- [ROUTES] --------------------------------------------------------------------------

pub(crate) async fn reconcile(
    accounts: &Accounts,
    (subscription, group): (&str, &str),
    owner: &str,
    table: &TableIdentity,
    (destination, hop): (IpNet, Option<&NextHop>),
    previous: Option<&CloudRoute>,
    attempt: Uuid,
) -> Result<Outcome<Option<CloudRoute>>, VendorsError> {
    let manager = accounts.azure(owner).await?;
    let scope = table_url(subscription, group, owner, None)?;
    let current_table = manager.find::<Resource<crate::azure::network::RouteTable>>(&scope).await?.ok_or_else(|| missing(owner))?;
    let table_matches = current_table.properties.as_ref().and_then(|properties| properties.resource_guid.as_deref()) == Some(table.identity.as_str());
    let tags = owned_by(&current_table);
    (table_matches && tags == Some(owner) && table.id.eq_ignore_ascii_case(scope.path())).ok_or_else(|| refuse(owner, "the route table identity or owner changed"))?;
    let name = route_name(owner, destination);
    let url = table_url(subscription, group, owner, Some(&name))?;
    let current = manager.find::<Resource<Route>>(&url).await?.map(|route| route_row(route, owner)).transpose()?;
    (current.as_ref() == previous).ok_or_else(|| refuse(&name, "the route changed before the request"))?;
    let revision = previous.map(|route| route.version.as_deref().filter(|_| route.managed).ok_or_else(|| refuse(&name, "a recorded managed route and provider version are required"))).transpose()?;
    let body = match hop {
        Some(NextHop::Address(address)) => Some(json!({
            "properties": {
                "addressPrefix": destination.to_string(),
                "nextHopIpAddress": address,
                "nextHopType": "VirtualAppliance"
            }
        })),
        None if current.is_some() => None,
        None => return Ok(Outcome::Ready(None)),
        Some(_) => return Err(refuse(owner, "the virtual appliance route requires an IP address")),
    };
    let operation = conditional(manager, url.clone(), body.as_ref(), revision, attempt).await?;
    match operation {
        Some(operation) => Ok(pending(&name, operation)),
        None => manager.find::<Resource<Route>>(&url).await?.map(|route| route_row(route, owner)).transpose().map(Outcome::Ready),
    }
}

// --- [TRANSPORT] -----------------------------------------------------------------------

fn table_url(subscription: &str, group: &str, table: &str, route: Option<&str>) -> Result<Url, VendorsError> {
    let path = ["resourceGroups", group, "providers", "Microsoft.Network", "routeTables", table];
    let path = path.into_iter().chain(route.into_iter().flat_map(|name| ["routes", name])).collect::<Vec<_>>();
    resource(subscription, &path, NETWORK_API)
}

fn subnet_url(subscription: &str, group: &str, subnet: &str) -> Result<Url, VendorsError> {
    let (parent, segment) = subnet.rsplit_once("/subnets/").ok_or_else(|| refuse(subnet, "a fully qualified subnet ID is required"))?;
    super::target(subscription, group, parent, Some(segment))
        .and_then(|url| url.path().eq_ignore_ascii_case(subnet).then_some(url).ok_or_else(|| refuse(subnet, "the subnet is outside the selected network")))
}

async fn conditional(manager: &ResourceManager, url: Url, body: Option<&Value>, version: Option<&str>, attempt: Uuid) -> Result<Option<AzureOperation>, VendorsError> {
    let method = body.map_or(Method::Delete, |_| Method::Put);
    let revision = Some(version.map_or(Revision::New, Revision::Match));
    let response = manager.mutate("submit the route operation", method, &url, revision, Some(attempt), body).await?;
    AzureOperation::from_response(&url, &response).map_err(VendorsError::unconfirmed)
}
