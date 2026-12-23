use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join;
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, NetworkInterface, Reference, Resource, Revision, identified_url};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Machine, NextHop, Route, RouteProvider, RouteTable, TableAttachment, TableIdentity, gateway_prefix};
use crate::networks::azure::{Networks, PROVIDER, Subnet, canonical, is_ready, missing, refused};
use crate::networks::{Network, NetworkProvider, prefix_name};
use crate::outcome::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct SubnetRoutes {
    pub networks: Networks,
    pub subnet: String,
    pub owner: String,
}

#[async_trait(?Send)]
impl RouteProvider for SubnetRoutes {
    fn provider(&self) -> Provider { PROVIDER }

    fn subnet(&self) -> &str { &self.subnet }

    fn has_tables(&self) -> bool { true }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.networks.status(operation).await }

    async fn read(&self) -> Result<RouteTable, ProviderError> {
        let subnet_url = self.subnet_url()?;
        let (managed, subnet) = join(self.table(), self.networks.client.find::<Resource<Subnet>>(&subnet_url)).await;
        let properties = subnet?.and_then(|subnet| subnet.properties);
        let attached = properties.and_then(|properties| Some((properties.route_table?.id?.to_ascii_lowercase(), properties.provisioning_state)));
        let attached = attached.map(|(table, state)| {
            let ready = is_ready(&self.subnet, state.as_ref())?;
            Ok::<_, ProviderError>(TableAttachment { identity: format!("{}:{table}", self.subnet), table, ready })
        });
        let (managed, routes) = managed?.map_or_default(|(held, _, table)| (Some(held), table.routes));
        Ok(RouteTable { managed, attached: attached.transpose()?, routes: routes.into_iter().map(|native| self.route(native)).collect::<Result<_, _>>()?, inherited: BTreeSet::new() })
    }

    // --- [ROUTES]

    async fn put(&self, _: Option<&TableIdentity>, current: Option<&Route>, destination: IpNet, next_hop: &NextHop, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let NextHop::Address(address) = next_hop else { return Err(self.refused("a virtual appliance route needs an IP address")) };
        let body = json!({ "properties": { "addressPrefix": destination, "nextHopIpAddress": address, "nextHopType": "VirtualAppliance" } });
        let revision = match current {
            Some(route) => Revision::Match(route.revision.as_deref().ok_or_else(|| missing(&route.id))?),
            None => Revision::New,
        };
        self.networks.submit(&self.route_url(destination)?, Some(&body), revision, request).await
    }

    async fn remove(&self, _: Option<&TableIdentity>, route: &Route, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let revision = Revision::Match(route.revision.as_deref().ok_or_else(|| missing(&route.id))?);
        self.networks.submit(&self.route_url(route.destination)?, None, revision, request).await
    }

    // --- [TABLES]

    async fn create_table(&self, request: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> {
        let body = json!({ "location": self.networks.region, "tags": { "owner": self.owner, "request": request } });
        let operation = self.networks.submit(&self.networks.url("routeTables", &self.owner, None)?, Some(&body), Revision::New, request).await?;
        Outcome::of(PROVIDER, &self.owner, operation, async || Ok(self.table().await?.map(|(held, ..)| held))).await
    }

    async fn attach(&self, table: Option<&TableIdentity>, _: &[Machine<'_>], request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        let (table, _, native) = self.table().await?.filter(|(held, ..)| held.ready).zip(table).map(|(held, _)| held).ok_or_else(|| missing(&self.owner))?;
        native.subnets.is_empty().ok_or_else(|| self.refused("the route table is associated with another subnet"))?;
        let operation = self.networks.edit(&self.subnet_url()?, request, |properties| drop(properties.insert("routeTable".to_owned(), json!({ "id": table.id })))).await?;
        Outcome::of(PROVIDER, &self.subnet, operation, async || self.read().await.map(|observed| observed.attached)).await
    }

    async fn detach_table(&self, _: &TableAttachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.networks.edit(&self.subnet_url()?, request, |properties| drop(properties.remove("routeTable"))).await
    }

    async fn delete_table(&self, _: &TableIdentity, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some((_, etag, table)) = self.table().await? else { return Ok(None) };
        table.subnets.is_empty().ok_or_else(|| self.refused("the managed route table remains attached to a subnet"))?;
        self.networks.submit(&self.networks.url("routeTables", &self.owner, None)?, None, Revision::Match(&etag.ok_or_else(|| missing(&self.owner))?), request).await
    }

    // --- [NEXT_HOPS]

    async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let prefix = gateway_prefix(self, machine, gateway, destination)?;
        let subscription = &self.networks.subscription;
        let client = &self.networks.client;
        let found: Resource<VirtualMachine> = client.get(identified_url(subscription, machine.id, "Microsoft.Compute", "virtualMachines", COMPUTE_API)?).await?;
        let native = found.properties.ok_or_else(|| missing(machine.id))?;
        native.vm_id.is_some_and(|id| id.eq_ignore_ascii_case(machine.identity)).ok_or_else(|| refused(machine.id, "the gateway VM changed since it was recorded"))?;
        let interfaces = native.network_profile.map_or_default(|profile| profile.network_interfaces);
        let interfaces = futures::future::join_all(interfaces.into_iter().filter_map(|interface| interface.id).map(async |id| {
            let interface = client.get::<Resource<NetworkInterface>>(identified_url(subscription, &id, "Microsoft.Network", "networkInterfaces", NETWORK_API)?).await?;
            interface.properties.ok_or_else(|| missing(&id))
        }));
        let interfaces = interfaces.await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
        let addresses = interfaces.into_iter().filter(|interface| interface.enable_ip_forwarding == Some(true)).flat_map(|interface| interface.ip_configurations).filter_map(|held| held.properties);
        let addresses = addresses.filter(|held| held.primary != Some(false) && held.subnet.as_ref().and_then(|subnet| subnet.id.as_deref()).is_some_and(|id| id.eq_ignore_ascii_case(&gateway.id)));
        let addresses = addresses.filter_map(|held| held.private_ip_address?.parse::<IpAddr>().ok()).filter(|address| prefix.contains(address));
        addresses.exactly_one().map(NextHop::Address).map_err(|_| refused(machine.id, "the gateway needs one forwarding address in its subnet"))
    }
}

impl SubnetRoutes {
    async fn table(&self) -> Result<Option<(TableIdentity, Option<String>, Table)>, ProviderError> {
        let url = self.networks.url("routeTables", &self.owner, None)?;
        let Some(found) = self.networks.client.resource::<Table>(&url).await? else { return Ok(None) };
        (found.tag("owner") == Some(&self.owner)).ok_or_else(|| self.refused("the route table with the matching name has another owner"))?;
        let table = found.properties.ok_or_else(|| missing(&self.owner))?;
        let identity = table.resource_guid.as_deref().ok_or_else(|| missing(&self.owner))?.to_ascii_lowercase();
        let ready = is_ready(&self.owner, table.provisioning_state.as_ref())?;
        Ok(Some((TableIdentity { id: canonical(&url), identity, ready }, found.etag, table)))
    }

    fn route(&self, native: Resource<TableRoute>) -> Result<Route, ProviderError> {
        let id = native.id.ok_or_else(|| missing(&self.owner))?.to_ascii_lowercase();
        let properties = native.properties.ok_or_else(|| missing(&id))?;
        let destination = properties.address_prefix.ok_or_else(|| missing(&id))?;
        let managed = native.name.is_some_and(|name| name.eq_ignore_ascii_case(&prefix_name(&self.owner, destination)));
        let ready = is_ready(&id, properties.provisioning_state.as_ref())?;
        Ok(Route { destination, id: id.clone(), identity: id, revision: native.etag, next_hop: properties.next_hop_ip_address.map(NextHop::Address), managed, ready })
    }

    fn route_url(&self, destination: IpNet) -> Result<azure_core::http::Url, ProviderError> { self.networks.url("routeTables", &self.owner, Some(("routes", &prefix_name(&self.owner, destination)))) }

    fn subnet_url(&self) -> Result<azure_core::http::Url, ProviderError> {
        let network = self.subnet.rsplit_once('/').and_then(|(parent, _)| parent.rsplit_once('/')).map_or("", |(network, _)| network);
        self.networks.subnet_url(network, &self.subnet)
    }
}

#[derive(Default, Deserialize)]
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
    next_hop_ip_address: Option<IpAddr>,
    provisioning_state: Option<PollerStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    network_profile: Option<NetworkProfile>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NetworkProfile {
    #[serde(default)]
    network_interfaces: Vec<Reference>,
}
