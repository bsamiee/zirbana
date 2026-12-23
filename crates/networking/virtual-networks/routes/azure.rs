use core::net::IpAddr;
use std::collections::BTreeSet;

use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use futures::future;
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, NetworkInterface, Reference, Resource, Revision, identified_url, resource_url};
use zirbana_accounts::{Provider, ProviderError};

use super::{Machine, NextHop, Route, RouteChange, RouteTable, TableAttachment, TableIdentity, gateway_prefix};
use crate::networks::azure::{Networks, Subnet, is_ready, missing, refused, submit};
use crate::networks::{Network, prefix_name};
use crate::operations::{Operation, Outcome};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Routes {
    pub networks: Networks,
    pub network: String,
    pub subnet: String,
    pub owner: String,
}

impl Routes {
    pub async fn read(&self) -> Result<RouteTable, ProviderError> {
        let subnet_url = self.subnet_url()?;
        let (table, subnet) = future::join(self.find_table(), self.networks.client.find::<Resource<Subnet>>(&subnet_url)).await;
        let table = table?;
        let managed = table.as_ref().map(|table| self.identity(table)).transpose()?;
        let attached = subnet?.as_ref().map(attachment).transpose()?.flatten();
        let routes = table.into_iter().filter_map(|table| table.properties).flat_map(|properties| properties.routes).map(|native| route(native, &self.owner)).collect::<Result<_, _>>()?;
        Ok(RouteTable { managed, attached, routes, inherited: BTreeSet::new() })
    }

    // --- [ROUTES]

    pub(super) async fn update(&self, table: Option<&TableIdentity>, change: RouteChange<'_>, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let RouteChange { destination, next_hop, previous } = change;
        let owner = self.owner.as_str();
        let table = table.ok_or_else(|| refused(owner, "the route needs a managed route table"))?;
        let current_table = self.find_table().await?.ok_or_else(|| missing(owner))?;
        let held = self.identity(&current_table)?;
        (is_same_table(&held, &TableIdentity { ready: held.ready, ..table.clone() }) && held.ready).ok_or_else(|| refused(owner, "the route table identity, owner or readiness changed"))?;
        let name = prefix_name(owner, destination);
        let url = self.table_url(Some(&name))?;
        let current = self.find_route(&url).await?;
        match (current.as_ref(), previous) {
            (None, None) => true,
            (Some(actual), Some(expected)) => is_same_route(actual, expected),
            (Some(_), None) | (None, Some(_)) => false,
        }
        .ok_or_else(|| refused(&name, "the route changed before the request"))?;
        let revision = match previous {
            Some(route) => Revision::Match(route.revision.as_deref().filter(|_| route.managed).ok_or_else(|| refused(&name, "a recorded managed route and its revision are required"))?),
            None => Revision::New,
        };
        let body = match next_hop {
            Some(NextHop::Address(_)) if current.as_ref().is_some_and(|route| route.managed && route.ready && route.next_hop.as_ref() == next_hop) => return Ok(Outcome::Ready(current)),
            Some(NextHop::Address(address)) => Some(json!({
                "properties": { "addressPrefix": destination, "nextHopIpAddress": address, "nextHopType": "VirtualAppliance" }
            })),
            Some(NextHop::Interface(_) | NextHop::Machine(_) | NextHop::NatGateway(_) | NextHop::Peering(_)) => return Err(refused(owner, "a virtual appliance route requires an IP address")),
            None if current.is_none() => return Ok(Outcome::Ready(None)),
            None => None,
        };
        match submit(&self.networks.client, &url, body.as_ref(), revision, request).await? {
            Some(operation) => Ok(Outcome::pending(&name, operation)),
            None => self
                .find_route(&url)
                .await
                .and_then(|observed| if body.is_none() || observed.is_some() { Ok(observed) } else { Err(missing(&name)) })
                .map(Outcome::Ready)
                .map_err(ProviderError::unconfirmed),
        }
    }

    async fn find_route(&self, url: &Url) -> Result<Option<Route>, ProviderError> { self.networks.client.find::<Resource<TableRoute>>(url).await?.map(|native| route(native, &self.owner)).transpose() }

    // --- [TABLES]

    pub(super) async fn create_table(&self, request: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> {
        let body = json!({ "location": self.networks.region, "tags": { "owner": self.owner, "request": request } });
        match submit(&self.networks.client, &self.table_url(None)?, Some(&body), Revision::New, request).await? {
            Some(operation) => Ok(Outcome::pending(&self.owner, operation)),
            None => self.find_table().await.and_then(|found| found.ok_or_else(|| missing(&self.owner))).and_then(|table| self.identity(&table)).map(Outcome::Ready).map_err(ProviderError::unconfirmed),
        }
    }

    pub(super) async fn attach_table(&self, table: &TableIdentity, request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        let subnet = self.subnet.as_str();
        let current_table = self.find_table().await?.ok_or_else(|| missing(&self.owner))?;
        let held = self.identity(&current_table)?;
        (is_same_table(&held, table) && held.ready).ok_or_else(|| refused(&self.owner, "the managed table identity or readiness changed"))?;
        current_table
            .properties
            .is_some_and(|properties| properties.subnets.iter().all(|item| item.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(subnet))))
            .ok_or_else(|| refused(&self.owner, "the table has associations to other subnets"))?;
        let url = self.subnet_url()?;
        let mut body = self.networks.client.find::<Value>(&url).await?.ok_or_else(|| missing(subnet))?;
        let before = Resource::<Subnet>::deserialize(&body).map_err(ProviderError::sdk(PROVIDER, "decode the subnet"))?;
        match attachment(&before)? {
            Some(attached) if attached.table.eq_ignore_ascii_case(&table.id) => return Ok(Outcome::Ready(attached)),
            Some(_) => return Err(refused(subnet, "the subnet already has another route table")),
            None => {}
        }
        let properties = before.properties.as_ref().ok_or_else(|| missing(subnet))?;
        is_ready(subnet, properties.provisioning_state.as_ref())?.ok_or_else(|| refused(subnet, "the subnet is not ready"))?;
        let revision = before.etag.as_deref().ok_or_else(|| missing(subnet))?;
        body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(subnet))?.insert("routeTable".to_owned(), json!({ "id": table.id }));
        match submit(&self.networks.client, &url, Some(&body), Revision::Match(revision), request).await? {
            Some(operation) => Ok(Outcome::pending(subnet, operation)),
            None => self
                .networks
                .client
                .find::<Resource<Subnet>>(&url)
                .await
                .and_then(|found| found.as_ref().map(attachment).transpose().map(Option::flatten))
                .and_then(|attached| attached.ok_or_else(|| missing(subnet)))
                .map(Outcome::Ready)
                .map_err(ProviderError::unconfirmed),
        }
    }

    pub(super) async fn detach_table(&self, expected: &TableAttachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let subnet = self.subnet.as_str();
        let url = self.subnet_url()?;
        let Some(mut body) = self.networks.client.find::<Value>(&url).await? else { return Ok(None) };
        let before = Resource::<Subnet>::deserialize(&body).map_err(ProviderError::sdk(PROVIDER, "decode the subnet"))?;
        let Some(current) = attachment(&before)? else { return Ok(None) };
        let table = self.find_table().await?.ok_or_else(|| missing(&self.owner)).and_then(|table| self.identity(&table))?;
        (is_same_attachment(&current, expected) && table.id.eq_ignore_ascii_case(&current.table)).ok_or_else(|| refused(&self.owner, "the route table attachment changed"))?;
        let revision = before.etag.as_deref().ok_or_else(|| missing(subnet))?;
        body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(subnet))?.remove("routeTable");
        submit(&self.networks.client, &url, Some(&body), Revision::Match(revision), request).await
    }

    pub(super) async fn delete_table(&self, expected: &TableIdentity, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(current) = self.find_table().await? else { return Ok(None) };
        let held = self.identity(&current)?;
        (is_same_table(&held, expected) && current.properties.is_some_and(|properties| properties.subnets.is_empty()))
            .ok_or_else(|| refused(&self.owner, "the managed route table changed or remains attached"))?;
        let revision = current.etag.as_deref().ok_or_else(|| missing(&self.owner))?;
        submit(&self.networks.client, &self.table_url(None)?, None, Revision::Match(revision), request).await
    }

    async fn find_table(&self) -> Result<Option<Resource<Table>>, ProviderError> { self.networks.client.find(&self.table_url(None)?).await }

    fn identity(&self, table: &Resource<Table>) -> Result<TableIdentity, ProviderError> {
        let owner = self.owner.as_str();
        (table.tag("owner") == Some(owner)).ok_or_else(|| refused(owner, "the route table name belongs to another owner"))?;
        table.location.as_deref().is_some_and(|region| region.eq_ignore_ascii_case(&self.networks.region)).ok_or_else(|| refused(owner, "the route table belongs to another region"))?;
        let url = self.table_url(None)?;
        let id = table.id.clone().filter(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| missing(owner))?;
        let properties = table.properties.as_ref().ok_or_else(|| missing(owner))?;
        let identity = properties.resource_guid.clone().ok_or_else(|| missing(owner))?;
        Ok(TableIdentity { id, identity, ready: is_ready(owner, properties.provisioning_state.as_ref())? })
    }

    // --- [NEXT_HOPS]

    pub(super) async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let prefix = gateway_prefix(PROVIDER, &self.subnet, machine, gateway, destination)?;
        let gateway = gateway.id.as_str();
        let (client, subscription) = (&self.networks.client, self.networks.subscription.as_str());
        gateway
            .rsplit_once("/subnets/")
            .is_some_and(|(network, _)| network.eq_ignore_ascii_case(&self.network))
            .ok_or_else(|| refused(gateway, "the gateway must be in the selected virtual network"))?;
        let url = identified_url(subscription, machine.id, "Microsoft.Compute", "virtualMachines", COMPUTE_API)?;
        let properties = client.get::<Resource<VirtualMachine>>(url).await?.properties.ok_or_else(|| missing(machine.id))?;
        properties.vm_id.is_some_and(|id| id.eq_ignore_ascii_case(machine.identity)).ok_or_else(|| refused(machine.id, "the virtual machine changed since it was recorded"))?;
        let interfaces = properties.network_profile.into_iter().flat_map(|profile| profile.network_interfaces);
        let interfaces = future::join_all(interfaces.map(async |interface| {
            let id = interface.id.ok_or_else(|| missing(machine.id))?;
            let endpoint = identified_url(subscription, &id, "Microsoft.Network", "networkInterfaces", NETWORK_API)?;
            client.get::<Resource<NetworkInterface>>(endpoint).await?.properties.ok_or_else(|| missing(&id))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        interfaces
            .into_iter()
            .filter(|interface| interface.enable_ip_forwarding == Some(true))
            .flat_map(|interface| interface.ip_configurations)
            .filter_map(|configuration| configuration.properties)
            .filter(|address| address.primary != Some(false))
            .filter(|address| address.subnet.as_ref().and_then(|subnet| subnet.id.as_deref()).is_some_and(|id| id.eq_ignore_ascii_case(gateway)))
            .filter_map(|address| address.private_ip_address)
            .map(|address| address.parse::<IpAddr>().map_err(ProviderError::sdk(PROVIDER, "decode the gateway's subnet addresses")))
            .collect::<Result<BTreeSet<_>, _>>()?
            .into_iter()
            .filter(|address| prefix.contains(address))
            .exactly_one()
            .map(NextHop::Address)
            .map_err(|_| refused(machine.id, "one forwarding-enabled interface address is required in the selected subnet"))
    }

    // --- [ADDRESSES]

    fn table_url(&self, route: Option<&str>) -> Result<Url, ProviderError> {
        let path = ["resourceGroups", &self.networks.resource_group, "providers", "Microsoft.Network", "routeTables", &self.owner];
        resource_url(&self.networks.subscription, &path.into_iter().chain(route.into_iter().flat_map(|name| ["routes", name])).collect::<Vec<_>>(), NETWORK_API)
    }

    fn subnet_url(&self) -> Result<Url, ProviderError> {
        let subnet = self.subnet.as_str();
        let (network, name) = subnet.rsplit_once("/subnets/").ok_or_else(|| refused(subnet, "a fully qualified subnet ID is required"))?;
        let url = self.networks.url(network, Some(name))?;
        url.path().eq_ignore_ascii_case(subnet).ok_or_else(|| refused(subnet, "the subnet is outside the selected network"))?;
        Ok(url)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Table {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    #[serde(default)]
    routes: Vec<Resource<TableRoute>>,
    #[serde(default)]
    subnets: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TableRoute {
    address_prefix: Option<IpNet>,
    next_hop_type: Option<String>,
    next_hop_ip_address: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    network_profile: Option<NetworkProfile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NetworkProfile {
    #[serde(default)]
    network_interfaces: Vec<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn attachment(subnet: &Resource<Subnet>) -> Result<Option<TableAttachment>, ProviderError> {
    let id = subnet.id.as_ref().ok_or_else(|| missing("subnet"))?;
    let properties = subnet.properties.as_ref().ok_or_else(|| missing(id))?;
    properties
        .route_table
        .as_ref()
        .map(|referenced| {
            let table = referenced.id.clone().ok_or_else(|| missing(id))?;
            let ready = is_ready(id, properties.provisioning_state.as_ref())?;
            let identity = format!("{id}:{table}");
            Ok(TableAttachment { table, identity, ready })
        })
        .transpose()
}

fn route(native: Resource<TableRoute>, owner: &str) -> Result<Route, ProviderError> {
    let id = native.id.ok_or_else(|| missing(owner))?;
    let properties = native.properties.ok_or_else(|| missing(&id))?;
    let destination = properties.address_prefix.ok_or_else(|| missing(&id))?;
    let is_appliance = properties.next_hop_type.is_some_and(|kind| kind.eq_ignore_ascii_case("VirtualAppliance"));
    let next_hop = is_appliance
        .then(|| {
            let address = properties.next_hop_ip_address.ok_or_else(|| missing(&id))?;
            address.parse().map(NextHop::Address).map_err(ProviderError::sdk(PROVIDER, "decode a virtual appliance address"))
        })
        .transpose()?;
    let managed = native.name.is_some_and(|name| name.eq_ignore_ascii_case(&prefix_name(owner, destination)));
    let ready = is_ready(&id, properties.provisioning_state.as_ref())?;
    Ok(Route { destination, id: id.clone(), identity: id, revision: native.etag, next_hop, managed, ready })
}

fn is_same_table(actual: &TableIdentity, expected: &TableIdentity) -> bool {
    actual.id.eq_ignore_ascii_case(&expected.id) && actual.identity.eq_ignore_ascii_case(&expected.identity) && actual.ready == expected.ready
}

fn is_same_attachment(actual: &TableAttachment, expected: &TableAttachment) -> bool {
    actual.table.eq_ignore_ascii_case(&expected.table) && actual.identity.eq_ignore_ascii_case(&expected.identity) && actual.ready == expected.ready
}

fn is_same_route(actual: &Route, expected: &Route) -> bool {
    actual.id.eq_ignore_ascii_case(&expected.id)
        && actual.identity.eq_ignore_ascii_case(&expected.identity)
        && (actual.destination, &actual.revision, &actual.next_hop, actual.managed, actual.ready) == (expected.destination, &expected.revision, &expected.next_hop, expected.managed, expected.ready)
}
