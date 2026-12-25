use core::future::ready;
use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NetworkInterface, Reference, Resource as Native, ResourceType, Subscription};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, Owner, ProviderError, Refusal, Submission, is_same};

use super::{NETWORKS, PROVIDER, attached, detach, edit, observed, parent, refer, rewrite, sibling};
use crate::networks::{named, named_owner, part_name};
use crate::resources::{Forwarder, IpForwarding, NextHop, Route, RouteTable, Routing};

// --- [VALUES] --------------------------------------------------------------------------

const TABLES: ResourceType = ResourceType { name: "routeTables", ..NETWORKS };
const MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
const INTERFACES: ResourceType = ResourceType { name: "networkInterfaces", ..NETWORKS };

const FORWARDING: &str = "ip-forwarding";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Table {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    #[serde(default)]
    routes: Vec<Native<Value>>,
    #[serde(default)]
    subnets: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TableRoute {
    address_prefix: Option<String>,
    next_hop_ip_address: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    #[serde(default)]
    network_profile: NetworkProfile,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct NetworkProfile {
    network_interfaces: Vec<Reference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Interface {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    #[serde(flatten)]
    settings: NetworkInterface,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Kind<Subscription> for RouteTable {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = TABLES;

    fn id(account: &Subscription, _: &Routing<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, TABLES, owner).map(Some) }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let Table { provisioning_state, resource_guid, routes, subnets } = native.decode()?;
        let subnets = subnets.iter().filter_map(|subnet| attached(Some(subnet))).collect::<BTreeSet<_>>();
        let network = subnets.first().map(|subnet| parent(subnet, NETWORKS.name, "subnets")).transpose()?.unwrap_or_default();
        let routes = routes.iter().map(route).filter_map(Result::transpose).collect::<Result<_, _>>()?;
        observed(native, resource_guid, provisioning_state.as_ref(), Self { network, subnets, routes, inherited: BTreeSet::new() })
    }

    async fn create(account: &Subscription, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&named(owner), owner, json!({ "properties": { "routes": routed(&wanted, owner, Vec::new())? } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &Routing<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, held) = (&found.identity.id, &found.observed);
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(id, "its routes need an owner"))?;
        let governed = held.routes.iter().filter(|route| route.owned || wanted.routes.contains_key(&route.destination));
        let stated = wanted.routes.iter().filter(|(_, hop)| hop.is_some()).map(|(destination, hop)| (*destination, hop.as_ref()));
        let is_written = governed.map(|route| (route.destination, route.next_hop.as_ref())).eq(stated);
        match (is_written, held.subnets.contains(wanted.subnet)) {
            (false, _) => rewrite(account, TABLES, id, "routes", attempt, |rows| routed(wanted, owner, rows)).await,
            (true, false) => refer(account, wanted.subnet, "routeTable", id, &json!({ "id": id }), attempt).await,
            (true, true) => Ok(None),
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        detach(account, TABLES, &found.identity.id, "routeTable", attempt).await
    }
}

fn route(native: &Native<Value>) -> Result<Option<Route>, ProviderError> {
    let held = native.decode::<TableRoute>()?;
    let next_hop = held.next_hop_ip_address.and_then(|address| address.parse::<IpAddr>().ok()).map(NextHop::Address);
    let owned = native.name.as_deref().and_then(named_owner).is_some();
    let ready = held.provisioning_state == Some(PollerStatus::Succeeded);
    let destination = held.address_prefix.and_then(|range| range.parse::<IpNet>().ok());
    destination.map(|destination| Ok(Route { destination, id: native.path()?.to_owned(), next_hop, owned, ready })).transpose()
}

fn routed(wanted: &Routing<'_>, owner: Uuid, held: Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError> {
    let is_governed = |route: &Route| route.owned || wanted.routes.contains_key(&route.destination);
    let kept = held.into_iter().map(|native| Ok::<_, ProviderError>(route(&native)?.is_none_or(|route| !is_governed(&route)).then(|| json!(native))));
    let stated = wanted.routes.iter().filter_map(|(destination, hop)| Some((destination, hop.as_ref()?))).map(|(destination, hop)| {
        let address = hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(wanted.subnet, "a route needs the IP address of its next hop"))?;
        Ok(json!({ "name": part_name(owner, destination), "properties": { "addressPrefix": destination, "nextHopIpAddress": address, "nextHopType": "VirtualAppliance" } }))
    });
    kept.filter_map(Result::transpose).chain(stated).collect()
}

// --- [IP_FORWARDING]

#[async_trait]
impl Kind<Subscription> for IpForwarding {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = INTERFACES;
    const MARKS: bool = false;

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Native<Value>, ProviderError>> {
        let forwards = |native: &Native<Value>| native.properties.as_ref().and_then(|held| held.get("enableIPForwarding")).and_then(Value::as_bool) == Some(true);
        account.resources(INTERFACES).try_filter(move |native| ready(forwards(native))).boxed()
    }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> { forwarding(native).map(|(_, found)| found) }

    async fn recover(account: &Subscription, Forwarder { subnet, machine, .. }: &Forwarder<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = account.fetch(MACHINES, &machine.identity.id).await? else { return Ok(None) };
        let VirtualMachine { vm_id, network_profile } = native.decode()?;
        let is_recorded = vm_id.is_some_and(|immutable| is_same(PROVIDER, &immutable, &machine.identity.immutable));
        let interfaces = network_profile.network_interfaces.into_iter().filter(|_| is_recorded).filter_map(|interface| interface.id);
        let interfaces = join_all(interfaces.map(async |interface| account.fetch(INTERFACES, &interface).await)).await.into_iter().filter_map(Result::transpose);
        let interfaces = interfaces.map(|interface| forwarding(interface?)).collect::<Result<Vec<_>, ProviderError>>()?.into_iter();
        let found = interfaces.filter(|(subnets, _)| subnets.contains(*subnet)).map(|(_, found)| found).max_by_key(|found| found.observed.enabled);
        Ok(found.map(|found| Observation { owner: if found.observed.enabled { found.owner } else { Some(Owner::Request(owner)) }, ..found }))
    }

    async fn create(_: &Subscription, Forwarder { machine, .. }: Forwarder<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        Err(PROVIDER.refuse(&machine.identity.id, Refusal::State("the recorded machine has no network interface in the subnet")))
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, _: &Forwarder<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(id, "its IP forwarding needs an owner"))?;
        forward(account, id, Some(owner), attempt).await
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, &found.identity.id, None, attempt).await }
}

fn forwarding(native: Native<Value>) -> Result<(BTreeSet<String>, Observation<IpForwarding>), ProviderError> {
    let Interface { provisioning_state, resource_guid, settings } = native.decode()?;
    let addresses = settings.ip_configurations.iter().filter_map(|held| held.properties.as_ref());
    let subnets = addresses.clone().filter_map(|held| attached(held.subnet.as_ref())).collect::<BTreeSet<_>>();
    let network = parent(subnets.first().ok_or_else(|| native.incomplete())?, NETWORKS.name, "subnets")?;
    let next_hops = addresses.filter_map(|held| Some((held, held.private_ip_address.as_deref()?.parse::<IpAddr>().ok()?)));
    let next_hops = next_hops.filter(|(held, address)| address.is_ipv6() || held.primary != Some(false)).map(|(_, address)| NextHop::Address(address)).collect();
    let owner = native.tag(FORWARDING).map(|mark| mark.to_owned().into());
    let forwarding = IpForwarding { network, enabled: settings.enable_ip_forwarding == Some(true), next_hops };
    Ok((subnets, Observation { owner, ..observed(native, resource_guid, provisioning_state.as_ref(), forwarding)? }))
}

async fn forward(account: &Subscription, interface: &str, owner: Option<Uuid>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let change = |native: &mut Native<Map<String, Value>>| {
        native.properties.get_or_insert_default().insert("enableIPForwarding".to_owned(), owner.is_some().into());
        let tags = native.tags.take().unwrap_or_default().into_iter().filter(|(key, _)| !key.eq_ignore_ascii_case(FORWARDING));
        native.tags = Some(tags.chain(owner.map(|owner| (FORWARDING.to_owned(), owner.to_string()))).collect());
        Ok(())
    };
    edit(account, INTERFACES, interface, attempt, change).await
}
