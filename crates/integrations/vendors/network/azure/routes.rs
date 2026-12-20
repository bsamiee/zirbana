use core::net::IpAddr;
use std::collections::BTreeSet;

use azure_core::http::headers::HeaderName;
use azure_core::http::{Method, Request, Url};
use azure_mgmt_network::models::{NetworkInterface, Resource, Route, RouteNextHopType, RoutePropertiesFormat, RouteTable, SubResource, Subnet};
use ipnet::IpNet;
use itertools::Itertools;
use serde_json::Value;

use super::{missing, pending, read, ready, refuse};
use crate::azure::{Operation, ResourceManager, resource};
use crate::network::Error;
use crate::network::{CloudRoute, NextHop, TableAttachment, TableIdentity, VirtualMachine};
use crate::account::{Accounts, Provider};
use crate::error::sdk;

// --- [OBSERVATIONS] --------------------------------------------------------------------

pub(crate) async fn observe(accounts: &Accounts<'_>, subscription: &str, group: &str, region: &str, subnet: &str, owner: &str) -> Result<crate::network::RouteTable, Error> {
    let manager = accounts.azure(owner).await?;
    let endpoint = table_url(subscription, group, owner, None)?;
    let network = subnet_url(subscription, group, subnet)?;
    let (table, segment) = tokio::join!(read::<RouteTable>(manager, endpoint.clone()), read::<Subnet>(manager, network));
    let table = table?;
    let managed = table.as_ref().map(|table| table_identity(table, &endpoint, region, owner)).transpose()?;
    let attached = segment?.as_ref().map(attachment).transpose()?.flatten();
    let routes = table.into_iter().filter_map(|table| table.properties).flat_map(|properties| properties.routes.into_iter()).map(|route| route_row(route, owner)).collect::<Result<_, _>>()?;
    Ok(crate::network::RouteTable { managed, attached, routes, inherited: BTreeSet::new() })
}

fn table_identity(table: &RouteTable, url: &Url, region: &str, owner: &str) -> Result<TableIdentity, Error> {
    let owned = table.resource.tags.as_ref().and_then(|tags| tags.get(env!("CARGO_PKG_NAME"))).and_then(Value::as_str) == Some(owner);
    owned.ok_or_else(|| refuse(owner, "the route table name belongs to another account owner"))?;
    (table.resource.location.as_deref().is_some_and(|actual| actual.eq_ignore_ascii_case(region))).ok_or_else(|| refuse(owner, "the route table belongs to another region"))?;
    let id = table.resource.id.as_ref().filter(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| missing(owner))?.clone();
    let properties = table.properties.as_ref().ok_or_else(|| missing(owner))?;
    let identity = properties.resource_guid.as_ref().ok_or_else(|| missing(owner))?.clone();
    let ready = ready(owner, properties.provisioning_state.clone())?;
    Ok(TableIdentity { id, identity, ready })
}

fn attachment(subnet: &Subnet) -> Result<Option<TableAttachment>, Error> {
    let id = subnet.sub_resource.id.as_ref().ok_or_else(|| missing("subnet"))?;
    let properties = subnet.properties.as_ref().ok_or_else(|| missing(id))?;
    let Some(referenced) = &properties.route_table else { return Ok(None) };
    let table = referenced.resource.id.as_ref().ok_or_else(|| missing(id))?.clone();
    let ready = ready(id, properties.provisioning_state.clone())?;
    Ok(Some(TableAttachment { identity: format!("{id}:{table}"), table, ready }))
}

fn route_row(route: Route, owner: &str) -> Result<CloudRoute, Error> {
    let id = route.sub_resource.id.ok_or_else(|| missing(owner))?;
    let properties = route.properties.ok_or_else(|| missing(&id))?;
    let destination = properties.address_prefix.ok_or_else(|| missing(&id))?.parse().map_err(sdk(Provider::Azure, "decode a subnet route CIDR"))?;
    let next_hop = match (properties.next_hop_type, properties.next_hop_ip_address) {
        (RouteNextHopType::VirtualAppliance, Some(address)) => Some(NextHop::Address(address.parse().map_err(sdk(Provider::Azure, "decode a virtual appliance address"))?)),
        _ => None,
    };
    let managed = route.name.as_deref() == Some(crate::network::route_name(owner, destination).as_str());
    let ready = ready(&id, properties.provisioning_state)?;
    Ok(CloudRoute { destination, id: id.clone(), identity: id, version: route.etag, next_hop, managed, ready })
}

// --- [TABLES] --------------------------------------------------------------------------

pub(crate) async fn create_table(accounts: &Accounts<'_>, subscription: &str, group: &str, region: &str, owner: &str) -> Result<TableIdentity, Error> {
    let manager = accounts.azure(owner).await?;
    let url = table_url(subscription, group, owner, None)?;
    let tags = serde_json::to_value(std::collections::BTreeMap::from([(env!("CARGO_PKG_NAME"), owner)])).map_err(sdk(Provider::Azure, "encode route table ownership"))?;
    let body = RouteTable { resource: Resource { location: Some(region.to_owned()), tags: Some(tags), ..Resource::default() }, ..RouteTable::default() };
    let submitted = super::submit(manager, url.clone(), &body).await?;
    let table = read::<RouteTable>(manager, url.clone()).await?.ok_or_else(|| submitted.map_or_else(|| missing(owner), |receipt| pending(owner, receipt)))?;
    table_identity(&table, &url, region, owner)
}

pub(crate) async fn attach_table(accounts: &Accounts<'_>, subscription: &str, group: &str, region: &str, subnet: &str, owner: &str, target: &TableIdentity) -> Result<TableAttachment, Error> {
    let manager = accounts.azure(owner).await?;
    let scope = table_url(subscription, group, owner, None)?;
    let owned = read::<RouteTable>(manager, scope.clone()).await?.ok_or_else(|| missing(owner))?;
    let selected = table_identity(&owned, &scope, region, owner)?;
    (&selected == target && selected.ready).ok_or_else(|| refuse(owner, "the managed table identity or readiness changed"))?;
    owned
        .properties
        .as_ref()
        .is_some_and(|properties| properties.subnets.iter().all(|item| item.sub_resource.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(subnet))))
        .ok_or_else(|| refuse(owner, "the table has associations to other subnets"))?;
    let url = subnet_url(subscription, group, subnet)?;
    let before = read::<Value>(manager, url.clone()).await?.ok_or_else(|| missing(subnet))?;
    let typed: Subnet = serde_json::from_value(before.clone()).map_err(sdk(Provider::Azure, "decode the updated subnet"))?;
    match attachment(&typed)? {
        Some(held) if held.table.eq_ignore_ascii_case(&target.id) => return Ok(held),
        Some(_) => return Err(refuse(subnet, "the subnet already has another route table")),
        None => {}
    }
    let version = typed.etag.as_deref().ok_or_else(|| missing(subnet))?;
    let mut body = before;
    let properties = body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(subnet))?;
    let reference = SubResource { id: Some(target.id.clone()) };
    properties.insert("routeTable".to_owned(), serde_json::to_value(reference).map_err(sdk(Provider::Azure, "encode the table reference"))?);
    let submitted = conditional(manager, url.clone(), Some(&body), Some(version)).await?;
    let observed = read::<Subnet>(manager, url).await?.ok_or_else(|| missing(subnet))?;
    attachment(&observed)?.ok_or_else(|| submitted.map_or_else(|| missing(subnet), |receipt| pending(subnet, receipt)))
}

// --- [NEXT HOPS] -----------------------------------------------------------------------

pub(crate) async fn next_hop(accounts: &Accounts<'_>, subscription: &str, parent: &str, subnet: &str, prefix: IpNet, machine: VirtualMachine<'_>) -> Result<NextHop, Error> {
    let manager = accounts.azure(machine.reference).await?;
    subnet.rsplit_once("/subnets/").is_some_and(|(vpc, _)| vpc.eq_ignore_ascii_case(parent)).ok_or_else(|| refuse(subnet, "the gateway must be in the selected virtual network"))?;
    let path = machine.reference.split('/').collect::<Vec<_>>();
    let ["", "subscriptions", scope, "resourceGroups", group, "providers", provider, "virtualMachines", vm] = path.as_slice() else {
        return Err(refuse(machine.reference, "a fully qualified virtual machine identity is required"));
    };
    (*scope == subscription && provider.eq_ignore_ascii_case("Microsoft.Compute")).ok_or_else(|| refuse(machine.reference, "the virtual machine is outside the selected account"))?;
    let url = resource(subscription, &["resourceGroups", group, "providers", "Microsoft.Compute", "virtualMachines", vm], "2026-03-01")?;
    let info: azure_mgmt_compute::models::VirtualMachine = manager.get(url).await?;
    let properties = info.properties.ok_or_else(|| missing(machine.reference))?;
    (properties.vm_id.as_deref() == Some(machine.identity)).ok_or_else(|| refuse(machine.reference, "the virtual machine changed since its recorded allocation"))?;
    let interfaces = properties.network_profile.into_iter().flat_map(|profile| profile.network_interfaces);
    let mut reachable = BTreeSet::new();
    for interface in interfaces {
        let id = interface.sub_resource.id.ok_or_else(|| missing(machine.reference))?;
        let path = id.split('/').collect::<Vec<_>>();
        let ["", "subscriptions", scope, "resourceGroups", group, "providers", namespace, "networkInterfaces", name] = path.as_slice() else {
            return Err(refuse(&id, "network interface identity is outside the selected account"));
        };
        (*scope == subscription && namespace.eq_ignore_ascii_case("Microsoft.Network")).ok_or_else(|| refuse(&id, "network interface identity is outside the selected account"))?;
        let url = resource(subscription, &["resourceGroups", group, "providers", "Microsoft.Network", "networkInterfaces", name], "2026-03-01")?;
        let interface: NetworkInterface = manager.get(url).await?;
        let properties = interface.properties.ok_or_else(|| missing(&id))?;
        let subnet_scoped = properties
            .ip_configurations
            .into_iter()
            .filter_map(|row| row.properties)
            .filter(|config| config.primary != Some(false))
            .filter(|config| config.subnet.as_ref().and_then(|subnet| subnet.sub_resource.id.as_deref()).is_some_and(|id| id.eq_ignore_ascii_case(subnet)));
        let addresses = subnet_scoped
            .filter_map(|config| config.private_ip_address)
            .map(|ip| ip.parse::<IpAddr>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(sdk(Provider::Azure, "decode the gateway's subnet addresses"))?;
        reachable.extend(addresses.into_iter().filter(|ip| properties.enable_ip_forwarding == Some(true) && prefix.contains(ip)));
    }
    reachable.into_iter().exactly_one().map(NextHop::Address).map_err(|_| refuse(machine.reference, "one forwarding-enabled interface address is required in the selected subnet"))
}

// --- [ROUTES] --------------------------------------------------------------------------

pub(crate) async fn reconcile(
    accounts: &Accounts<'_>,
    subscription: &str,
    group: &str,
    owner: &str,
    table: &TableIdentity,
    destination: IpNet,
    hop: Option<&NextHop>,
    previous: Option<&CloudRoute>,
) -> Result<Option<CloudRoute>, Error> {
    let manager = accounts.azure(owner).await?;
    let scope = table_url(subscription, group, owner, None)?;
    let owned = read::<RouteTable>(manager, scope.clone()).await?.ok_or_else(|| missing(owner))?;
    let table_matches = owned.properties.as_ref().and_then(|properties| properties.resource_guid.as_deref()) == Some(table.identity.as_str());
    let tags = owned.resource.tags.as_ref().and_then(|tags| tags.get(env!("CARGO_PKG_NAME"))).and_then(Value::as_str);
    (table_matches && tags == Some(owner) && table.id.eq_ignore_ascii_case(scope.path())).ok_or_else(|| refuse(owner, "the route table identity or owner changed"))?;
    let name = crate::network::route_name(owner, destination);
    let url = table_url(subscription, group, owner, Some(&name))?;
    let current = read::<Route>(manager, url.clone()).await?.map(|route| route_row(route, owner)).transpose()?;
    (current.as_ref() == previous).ok_or_else(|| refuse(&name, "the route changed before the request"))?;
    let revision = previous.map(|route| route.version.as_deref().filter(|_| route.managed).ok_or_else(|| refuse(&name, "a recorded managed route and provider version are required"))).transpose()?;
    let body = match hop {
        Some(NextHop::Address(address)) => {
            let properties = RoutePropertiesFormat {
                address_prefix: Some(destination.to_string()),
                next_hop_ip_address: Some(address.to_string()),
                ..RoutePropertiesFormat::new(RouteNextHopType::VirtualAppliance)
            };
            Some(Route { properties: Some(properties), ..Route::default() })
        }
        None if current.is_some() => None,
        None => return Ok(None),
        Some(_) => return Err(refuse(owner, "the virtual appliance route requires an IP address")),
    };
    conditional(manager, url.clone(), body.as_ref(), revision).await?;
    read::<Route>(manager, url).await?.map(|route| route_row(route, owner)).transpose()
}

// --- [TRANSPORT] -----------------------------------------------------------------------

fn table_url(subscription: &str, group: &str, table: &str, route: Option<&str>) -> Result<Url, Error> {
    let path = ["resourceGroups", group, "providers", "Microsoft.Network", "routeTables", table];
    let path = path.into_iter().chain(route.into_iter().flat_map(|name| ["routes", name])).collect::<Vec<_>>();
    Ok(resource(subscription, &path, "2026-03-01")?)
}

fn subnet_url(subscription: &str, group: &str, subnet: &str) -> Result<Url, Error> {
    let (parent, segment) = subnet.rsplit_once("/subnets/").ok_or_else(|| refuse(subnet, "a fully qualified subnet ID is required"))?;
    super::target(subscription, group, parent, Some(segment))
        .and_then(|url| url.path().eq_ignore_ascii_case(subnet).then_some(url).ok_or_else(|| refuse(subnet, "the subnet is outside the selected network")))
}

async fn conditional(manager: &ResourceManager, url: Url, body: Option<&impl serde::Serialize>, version: Option<&str>) -> Result<Option<Operation>, Error> {
    let mut request = Request::new(url.clone(), body.map_or(Method::Delete, |_| Method::Put));
    body.map(|body| request.set_json(body)).transpose().map_err(sdk(Provider::Azure, "encode the route operation"))?;
    let (header, value) = version.map_or((HeaderName::from_static("if-none-match"), "*"), |version| (HeaderName::from_static("if-match"), version));
    request.insert_header(header, value.to_owned());
    let answer = manager.send(request).await.map_err(sdk(Provider::Azure, "submit the route operation"))?;
    Operation::from_response(&url, &answer).map_err(Error::from)
}
