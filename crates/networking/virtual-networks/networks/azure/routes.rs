use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NetworkInterface, Reference, Resource as Native, ResourceType, Subscription};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Discovery, Observation, Operation, ProviderError, Refusal, Submission, Supplier};

use super::{NETWORKS, PROVIDER, SUBNETS, attached, detach, edit, observed, parent, sibling, tagged};
use crate::networks::{named, part_name};
use crate::resources::{Forwarder, IpForwarding, NextHop, Route, RouteTable, Routing};

// --- [VALUES] --------------------------------------------------------------------------

const TABLES: ResourceType = ResourceType { name: "routeTables", ..NETWORKS };
const MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
const INTERFACES: ResourceType = ResourceType { name: "networkInterfaces", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Table {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    #[serde(default)]
    routes: Vec<Native<TableRoute>>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for RouteTable {
    const ENDPOINT: ResourceType = TABLES;

    fn id(account: &Subscription, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, TABLES, owner).map(Some) }

    async fn observe(_: &Subscription, id: String, native: Native<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let Table { provisioning_state, resource_guid, routes, subnets } = native.decode()?;
        let subnets = subnets.iter().filter_map(|subnet| attached(Some(subnet))).collect::<BTreeSet<_>>();
        let route = |route: Native<TableRoute>| {
            let held = route.properties?;
            Some(Route {
                destination: held.address_prefix?,
                id: route.id?,
                next_hop: held.next_hop_ip_address.map(NextHop::Address),
                owned: true,
                ready: held.provisioning_state == Some(PollerStatus::Succeeded),
            })
        };
        let network = subnets.first().map(|subnet| parent(subnet, NETWORKS.name, "subnets")).transpose()?.unwrap_or_default();
        let table = Self { network, subnets, routes: routes.into_iter().filter_map(route).collect(), inherited: BTreeSet::new() };
        observed(native, &id, resource_guid, provisioning_state.as_ref(), table)
    }

    async fn create(account: &Subscription, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&named(owner), owner, tagged(account, owner, &json!({ "routes": rows(&wanted, owner)? }))?).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &Routing<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, held) = (&found.identity.id, &found.observed);
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(id, "its routes need an owner"))?;
        let stated = wanted.routes.iter().filter_map(|(destination, hop)| Some((*destination, Some(hop.as_ref()?))));
        let is_written = held.routes.iter().map(|route| (route.destination, route.next_hop.as_ref())).sorted().eq(stated);
        let operation = if is_written { None } else { edit(account, TABLES, id, "routes", rows(wanted, owner)?, attempt).await? };
        match operation {
            None if !held.subnets.contains(wanted.subnet) => edit(account, SUBNETS, wanted.subnet, "routeTable", json!({ "id": id }), attempt).await,
            operation => Ok(operation),
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        detach::<Table>(account, TABLES, &found.identity.id, "routeTable", |table| table.subnets, attempt).await
    }
}

fn rows(wanted: &Routing<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    let stated = wanted.routes.iter().filter_map(|(destination, hop)| Some((destination, hop.as_ref()?)));
    let rows = stated.map(|(destination, hop)| {
        let address = hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(wanted.subnet, "a route needs the IP address of its next hop"))?;
        Ok(json!({ "name": part_name(owner, destination), "properties": { "addressPrefix": destination, "nextHopIpAddress": address, "nextHopType": "VirtualAppliance" } }))
    });
    rows.collect()
}

#[async_trait]
impl Supplier<IpForwarding> for Subscription {
    fn list(&self) -> Discovery<'_, IpForwarding> { self.resources::<VirtualMachine>(MACHINES).try_filter_map(async |native| forwarding(self, native, None).await).boxed() }

    async fn recover(&self, Forwarder { subnet, machine, .. }: &Forwarder<'_>, _: Uuid) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let id = &machine.identity.id;
        let native = self.client.get(self.url(MACHINES, id)?).await?;
        let found = forwarding(self, native, Some(subnet)).await?.ok_or_else(|| PROVIDER.refuse(id, "it has no network interface in the subnet"))?;
        found.identity.immutable.eq_ignore_ascii_case(&machine.identity.immutable).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
        Ok(Some(found))
    }
}

async fn forwarding(account: &Subscription, native: Native<VirtualMachine>, subnet: Option<&str>) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
    let ((id, immutable), profile) = native
        .id
        .clone()
        .zip(native.properties.map(|held| (held.vm_id, held.network_profile)))
        .and_then(|(id, (immutable, profile))| Some(((id, immutable?), profile)))
        .ok_or_else(|| ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a virtual machine")))?;
    let interfaces = profile.unwrap_or_default().network_interfaces.into_iter().filter_map(|interface| interface.id);
    let interfaces = join_all(interfaces.map(async |interface| {
        let held = account.client.get::<Native<NetworkInterface>>(account.url(INTERFACES, &interface)?).await?;
        held.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))
    }));
    let interfaces = interfaces.await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
    let addresses = interfaces.iter().flat_map(|interface| interface.ip_configurations.iter().map(move |held| (interface, held))).filter_map(|(interface, held)| {
        let held = held.properties.as_ref().filter(|held| held.primary != Some(false))?;
        let place = attached(held.subnet.as_ref()).filter(|place| subnet.is_none_or(|subnet| subnet == place))?;
        Some((place, interface.enable_ip_forwarding == Some(true), NextHop::Address(held.private_ip_address.as_deref()?.parse().ok()?)))
    });
    let addresses = addresses.collect::<Vec<_>>();
    let Some((place, ..)) = addresses.first() else { return Ok(None) };
    let forwarding = IpForwarding {
        network: parent(place, NETWORKS.name, "subnets")?,
        enabled: addresses.iter().all(|(_, enabled, _)| *enabled),
        next_hops: addresses.iter().map(|(.., hop)| hop.clone()).collect(),
    };
    Ok(Some(Observation::new(id, immutable, None, true, forwarding)))
}
