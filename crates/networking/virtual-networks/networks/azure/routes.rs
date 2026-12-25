use core::future::ready;
use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NetworkInterface, Reference, Resource as Native, ResourceType, Subscription};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, Owner, ProviderError, Refusal, Resource, Standing, Submission, Supplier, is_same};

use super::{NETWORKS, PROVIDER, attached, edit, observed, owner_of, parent, refer, rewrite, sibling};
use crate::networks::{named, part_name};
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
    vm_id: String,
    network_profile: NetworkProfile,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NetworkProfile {
    #[serde(default)]
    network_interfaces: Vec<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Kind<Subscription> for RouteTable {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = TABLES;

    fn id(account: &Subscription, _: &Routing<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, TABLES, owner).map(Some) }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let Table { routes, subnets } = native.decode()?;
        let subnets = subnets.iter().filter_map(|subnet| attached(Some(subnet))).collect::<BTreeSet<_>>();
        let network = subnets.first().map_or_default(|subnet| parent(subnet));
        let routes = routes.iter().map(route).filter_map(Result::transpose).collect::<Result<_, _>>()?;
        observed(native, Self { network, subnets, routes, inherited: BTreeSet::new() })
    }

    async fn create(account: &Subscription, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&named(owner), owner, json!({ "properties": { "routes": routed(&wanted, owner, Vec::new())? } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &Routing<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(id, "its routes need an owner"))?;
        let joined = found.clone().map(|table| Self { subnets: BTreeSet::from([wanted.subnet.to_owned()]), ..table });
        match Self::compare(&joined, wanted, PROVIDER) {
            Standing::Settled => refer(account, TABLES, id, wanted.subnet, true, attempt).await,
            _ => edit(account, TABLES, id, attempt, |native| rewrite(native, "routes", |rows| routed(wanted, owner, rows))).await,
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        match found.observed.subnets.first() {
            Some(subnet) => refer(account, TABLES, &found.identity.id, subnet, false, attempt).await,
            None => account.erase(TABLES, found, attempt).await,
        }
    }
}

fn route(native: &Native<Value>) -> Result<Option<Route>, ProviderError> {
    let (held, id) = (native.decode::<TableRoute>()?, native.path()?.to_owned());
    let next_hop = held.next_hop_ip_address.and_then(|address| address.parse().ok()).map(NextHop::Address);
    let (owned, ready) = (owner_of(&id).is_some(), held.provisioning_state == Some(PollerStatus::Succeeded));
    let destination = held.address_prefix.and_then(|range| range.parse().ok());
    Ok(destination.map(|destination| Route { destination, id, next_hop, owned, ready }))
}

fn routed(wanted: &Routing<'_>, owner: Uuid, held: Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError> {
    let is_foreign = |route: Route| !route.owned && !wanted.routes.contains_key(&route.destination);
    let kept = held.into_iter().map(|native| Ok::<_, ProviderError>(route(&native)?.is_none_or(is_foreign).then(|| json!(native))));
    let stated = wanted.routes.iter().filter_map(|(destination, hop)| Some((destination, hop.as_ref()?))).map(|(destination, hop)| {
        Ok(json!({ "name": part_name(owner, destination), "properties": { "addressPrefix": destination, "nextHopIpAddress": hop.try_as_address_ref(), "nextHopType": "VirtualAppliance" } }))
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
        account.resources(INTERFACES).try_filter(|native: &Native<Value>| ready(native.properties.as_ref().is_some_and(|held| held["enableIPForwarding"] == true))).boxed()
    }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> { forwarding(native).map(|(_, found)| found) }

    async fn recover(account: &Subscription, Forwarder { subnet, machine, .. }: &Forwarder<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = account.fetch(MACHINES, &machine.identity.id).await? else { return Ok(None) };
        let VirtualMachine { vm_id, network_profile } = native.decode()?;
        let is_recorded = is_same(PROVIDER, &vm_id, &machine.identity.immutable);
        let interfaces = network_profile.network_interfaces.into_iter().filter(|_| is_recorded).filter_map(|interface| interface.id);
        let held = join_all(interfaces.map(async |interface| account.fetch(INTERFACES, &interface).await?.map(forwarding).transpose())).await;
        let held = held.into_iter().collect::<Result<Vec<_>, ProviderError>>()?.into_iter().flatten();
        let inside = held.filter(|(place, _)| place == *subnet).map(|(_, found)| found);
        let found = inside.max_by_key(|found| (found.observed.enabled, found.is_owned_by(owner)));
        Ok(found.map(|found| Observation { owner: if found.observed.enabled { found.owner } else { Some(Owner::Request(owner)) }, ..found }))
    }

    async fn create(_: &Subscription, Forwarder { machine, .. }: Forwarder<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        Err(PROVIDER.refuse(&machine.identity.id, Refusal::State("the recorded machine has no network interface in the subnet")))
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, _: &Forwarder<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, found, true, attempt).await }

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let Self { network, next_hops, .. } = &found.observed;
        let leads = |table: &RouteTable| table.network == *network && table.routes.iter().filter_map(|route| route.next_hop.as_ref()).any(|hop| next_hops.contains(hop));
        let is_used = Supplier::<RouteTable>::list(account).try_any(|table| ready(leads(&table.observed))).await?;
        (!is_used).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("a route still leads to the machine")))
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, found, false, attempt).await }
}

fn forwarding(native: Native<Value>) -> Result<(String, Observation<IpForwarding>), ProviderError> {
    let settings = native.decode::<NetworkInterface>()?;
    let addresses = settings.ip_configurations.iter().filter_map(|held| held.properties.as_ref());
    let subnet = addresses.clone().find_map(|held| attached(held.subnet.as_ref())).ok_or_else(|| native.incomplete())?;
    let next_hops = addresses.filter_map(|held| held.private_ip_address.as_deref()?.parse::<IpAddr>().ok().filter(|address| address.is_ipv6() || held.primary != Some(false)));
    let forwarding = IpForwarding { network: parent(&subnet), enabled: settings.enable_ip_forwarding == Some(true), next_hops: next_hops.map(NextHop::Address).collect() };
    let owner = native.tag(FORWARDING).map(|mark| mark.to_owned().into());
    Ok((subnet, Observation { owner, ..observed(native, forwarding)? }))
}

async fn forward(account: &Subscription, found: &Observation<IpForwarding>, enabled: bool, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let owner = found.owning_request().filter(|_| enabled);
    let change = |native: &mut Native<Value>| {
        native.properties.get_or_insert_default()["enableIPForwarding"] = enabled.into();
        let tags = native.tags.take().unwrap_or_default().into_iter().filter(|(key, _)| !key.eq_ignore_ascii_case(FORWARDING));
        native.tags = Some(tags.chain(owner.map(|owner| (FORWARDING.to_owned(), owner.to_string()))).collect());
        Ok(())
    };
    edit(account, INTERFACES, &found.identity.id, attempt, change).await
}
