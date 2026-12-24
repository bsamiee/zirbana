use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, NetworkInterface, Reference, Resource as Native, identified_url};
use zirbana_accounts::{Observation, Operation, Owner, ProviderError, Refusal};

use super::{Networks, PROVIDER, Request, Revision, matching, missing, observed, parts, rule_name};
use crate::networks::Machine;
use crate::resources::{IpForwarding, NextHop, Resource, Route, RouteTable};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Table {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    #[serde(default)]
    routes: Vec<Native<TableRoute>>,
    #[serde(default)]
    pub subnets: Vec<Reference>,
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

impl Networks {
    pub(super) async fn put_routes(
        &self,
        request: &Request<'_>,
        id: &str,
        subnet: &str,
        routes: &BTreeMap<IpNet, Option<NextHop>>,
        found: Option<&Observation<Resource>>,
        attempt: Uuid,
    ) -> Result<Option<Operation>, ProviderError> {
        let held = found.and_then(|found| found.observed.try_as_route_table_ref());
        let stated = routes.iter().filter_map(|(destination, hop)| Some((*destination, hop.as_ref()?)));
        let is_written = held.is_some_and(|table| table.routes.iter().map(|route| (route.destination, route.next_hop.as_ref())).eq(stated.clone().map(|(destination, hop)| (destination, Some(hop)))));
        if !is_written {
            let rows = stated.map(|(destination, hop)| {
                let address = hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(id, "a route needs the IP address of its next hop"))?;
                Ok(json!({ "name": rule_name(request.owner, destination), "properties": { "addressPrefix": destination, "nextHopIpAddress": address, "nextHopType": "VirtualAppliance" } }))
            });
            let rows = rows.collect::<Result<Vec<_>, ProviderError>>()?;
            let body = json!({ "location": self.0.region()?, "tags": { (Owner::KEY): request.owner }, "properties": { "routes": rows } });
            let operation = self.submit(id, Some(&body), found.map_or(Ok(Revision::New), matching)?, attempt).await?;
            if operation.is_some() {
                return Ok(operation);
            }
        }
        if held.is_some_and(|table| table.subnets.contains(subnet)) { Ok(None) } else { self.edit(subnet, "routeTable", json!({ "id": id }), attempt).await }
    }

    pub(super) async fn ip_forwarding(&self, network: &str, subnet: &str, machine: &Machine) -> Result<Observation<Resource>, ProviderError> {
        let id = machine.identity.id.as_str();
        let native: Native<VirtualMachine> = self.0.client.get(identified_url(&self.0.id, id, "Microsoft.Compute", "virtualMachines", COMPUTE_API)?).await?;
        let native = native.properties.ok_or_else(|| missing(id))?;
        native.vm_id.is_some_and(|held| held.eq_ignore_ascii_case(&machine.identity.immutable)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
        let interfaces = native.network_profile.unwrap_or_default().network_interfaces.into_iter().filter_map(|interface| interface.id);
        let interfaces = join_all(interfaces.map(async |interface| {
            let url = identified_url(&self.0.id, &interface, "Microsoft.Network", "networkInterfaces", NETWORK_API)?;
            self.0.client.get::<Native<NetworkInterface>>(url).await?.properties.ok_or_else(|| missing(&interface))
        }));
        let interfaces = interfaces.await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
        let addresses = interfaces.iter().flat_map(|interface| interface.ip_configurations.iter().map(move |held| (interface, held))).filter_map(|(interface, held)| {
            let held = held.properties.as_ref().filter(|held| held.primary != Some(false))?;
            let is_within = held.subnet.as_ref()?.id.as_deref()?.eq_ignore_ascii_case(subnet);
            let address = held.private_ip_address.as_deref()?.parse().ok()?;
            is_within.then_some((interface.enable_ip_forwarding == Some(true), NextHop::Address(address)))
        });
        let (enabled, next_hops): (Vec<_>, _) = addresses.unzip();
        let forwarding = IpForwarding { network: network.to_owned(), enabled: !enabled.is_empty() && enabled.into_iter().all(|enabled| enabled), next_hops };
        Ok(Observation::new(id, &machine.identity.immutable, None, true, forwarding.into()))
    }
}

pub(super) fn table(native: &Native<Table>) -> Result<Observation<Resource>, ProviderError> {
    let (id, properties) = parts(native)?;
    let subnets = properties.subnets.iter().filter_map(|subnet| subnet.id.as_deref()).map(str::to_ascii_lowercase).collect::<BTreeSet<_>>();
    let route = |route: &Native<TableRoute>| {
        let held = route.properties.as_ref()?;
        let ready = held.provisioning_state == Some(PollerStatus::Succeeded);
        Some(Route { destination: held.address_prefix?, id: route.id.clone()?, next_hop: held.next_hop_ip_address.map(NextHop::Address), owned: true, ready })
    };
    let network = subnets.first().and_then(|subnet| subnet.rsplit_once("/subnets/")).map_or_default(|(network, _)| network.to_owned());
    let table = RouteTable { network, subnets, routes: properties.routes.iter().filter_map(route).collect(), inherited: BTreeSet::new() };
    observed(native, &id, properties.resource_guid.as_deref(), properties.provisioning_state.as_ref(), table.into())
}
