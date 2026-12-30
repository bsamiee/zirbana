use core::{future::ready, net::IpAddr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::{StreamExt, TryStreamExt, future::join_all, stream::BoxStream};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, NetworkProfile, Reference, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Resource, Submission, Supplier, SyncStatus, azure, is_same};

use super::{NETWORKS, PROVIDER, attached, observed, owner_of, parent_resource_id, rewrite, sibling_resource_id, update_subnet_attachment};
use crate::networks::part_name;
use crate::resources::{IpForwarding, IpForwardingRequest, NextHop, Route, RouteChange, RouteTable, RouteTableRequest};

// --- [VALUES] --------------------------------------------------------------------------

const TABLES: ResourceType = ResourceType { name: "routeTables", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Table {
    #[serde(default)]
    routes: Vec<azure::Resource<Value>>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Kind<Subscription> for RouteTable {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = TABLES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn id(account: &Subscription, _: &RouteTableRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling_resource_id(account, TABLES, owner).map(Some) }

    async fn observe(_: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let Table { routes, subnets } = native.decode()?;
        let subnets = subnets.iter().filter_map(|subnet| attached(Some(subnet))).collect::<BTreeSet<_>>();
        let network = subnets.first().map_or_default(|subnet| parent_resource_id(subnet));
        let routes = routes.iter().map(route).filter_map(Result::transpose).collect::<Result<BTreeSet<_>, _>>()?;
        observed(native, Self { network, subnets, routes, inherited: BTreeSet::new() })
    }

    async fn create(account: &Subscription, wanted: RouteTableRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&wanted, owner, json!({ "properties": { "routes": route_properties(&wanted, owner, &[])? } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &RouteTableRequest<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let owner = PROVIDER.owner(found)?;
        let joined = found.clone().map(|table| Self { subnets: BTreeSet::from([wanted.subnet.to_owned()]), ..table });
        match Self::compare(&joined, wanted, PROVIDER, ()).status() {
            SyncStatus::Synced => update_subnet_attachment(account, TABLES, wanted.subnet, (None, Some(id)), attempt).await,
            _ => account.edit(TABLES, id, attempt, |native| rewrite(native, "routes", |rows| route_properties(wanted, owner, &rows))).await,
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        match found.observed.subnets.first() {
            Some(subnet) => update_subnet_attachment(account, TABLES, subnet, (Some(&found.identity.id), None), attempt).await,
            None => account.erase(TABLES, found, attempt).await,
        }
    }
}

fn route(native: &azure::Resource<Value>) -> Result<Option<Route>, ProviderError> {
    let (held, id) = (native.decode::<TableRoute>()?, native.path()?.to_owned());
    let next_hop = held.next_hop_ip_address.and_then(|address| address.parse().ok()).map(NextHop::Address);
    let (owned, ready) = (owner_of(&id).is_some(), held.provisioning_state == Some(PollerStatus::Succeeded));
    let destination = held.address_prefix.and_then(|range| range.parse().ok());
    Ok(destination.map(|destination| Route { destination, id, next_hop, owned, ready }))
}

fn route_properties(request: &RouteTableRequest<'_>, owner: Uuid, natives: &[azure::Resource<Value>]) -> Result<Vec<Value>, ProviderError> {
    let routes = natives.iter().map(route).filter_map(Result::transpose).collect::<Result<_, _>>()?;
    let table = RouteTable { network: request.network.to_owned(), subnets: BTreeSet::new(), routes, inherited: BTreeSet::new() };
    let changes = table.changes(request).collect::<Vec<_>>();
    let is_left =
        |native: &azure::Resource<Value>| changes.iter().any(|change| matches!(change, RouteChange::Delete(route) | RouteChange::Replace { route, .. } if native.id.as_ref() == Some(&route.id)));
    let led = changes.iter().filter_map(|change| match change {
        RouteChange::Create { destination, next_hop } => Some((destination, next_hop)),
        RouteChange::Replace { route, next_hop } => Some((&route.destination, next_hop)),
        RouteChange::Delete(_) => None,
    });
    let written = led.map(|(destination, next_hop)| {
        let address = next_hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(destination, Refusal::Unsupported("a route needs an appliance address")))?;
        Ok(json!({ "name": part_name(owner, destination), "properties": { "addressPrefix": destination, "nextHopIpAddress": address, "nextHopType": "VirtualAppliance" } }))
    });
    natives.iter().filter(|native| !is_left(native)).map(|native| Ok(json!(native))).chain(written).collect()
}

// --- [IP_FORWARDING]

#[async_trait]
impl Kind<Subscription> for IpForwarding {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = NETWORK_INTERFACES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<Value>, ProviderError>> {
        account.resources(NETWORK_INTERFACES).try_filter(|native: &azure::Resource<Value>| ready(native.properties.as_ref().is_some_and(|held| held["enableIPForwarding"] == true))).boxed()
    }

    async fn observe(_: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> { forwarding(native).map(|(_, found)| found) }

    async fn find_order(account: &Subscription, IpForwardingRequest { subnet, machine, .. }: &IpForwardingRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = account.fetch(VIRTUAL_MACHINES, &machine.identity.id).await? else { return Ok(None) };
        let (immutable, profile) = native.properties.as_ref().and_then(|settings| Some((settings["vmId"].as_str()?, settings.get("networkProfile")?))).ok_or_else(|| native.incomplete())?;
        let is_recorded = is_same(PROVIDER, immutable, &machine.identity.immutable);
        let interfaces = PROVIDER.decode::<NetworkProfile>(profile)?.network_interfaces.into_iter().filter(|_| is_recorded).filter_map(|interface| interface.id);
        let held = join_all(interfaces.map(async |interface| account.fetch(NETWORK_INTERFACES, &interface).await?.map(forwarding).transpose())).await;
        let held = held.into_iter().collect::<Result<Vec<_>, ProviderError>>()?.into_iter().flatten();
        let inside = held.filter(|(place, _)| place == *subnet).map(|(_, found)| found);
        Ok(inside.max_by_key(|found| (found.observed.enabled, found.is_owned_by(owner))))
    }

    async fn create(_: &Subscription, IpForwardingRequest { machine, .. }: IpForwardingRequest<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        Err(PROVIDER.refuse(&machine.identity.id, Refusal::State("the recorded machine has no network interface in the subnet")))
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &IpForwardingRequest<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = wanted.machine.owner.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Foreign))?;
        forward(account, found, Some(owner), attempt).await
    }

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let Self { network, next_hops, .. } = &found.observed;
        let leads = |table: &RouteTable| table.network == *network && table.routes.iter().filter_map(|route| route.next_hop.as_ref()).any(|hop| next_hops.contains(hop));
        let is_used = Supplier::<RouteTable>::list(account).try_any(|table| ready(leads(&table.observed))).await?;
        (!is_used).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("a route still leads to the machine")))
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, found, None, attempt).await }
}

fn forwarding(native: azure::Resource<Value>) -> Result<(String, Observation<IpForwarding>), ProviderError> {
    let settings = native.decode::<NetworkInterface>()?;
    let addresses = settings.ip_configurations.iter().filter_map(|held| held.properties.as_ref());
    let subnet = addresses.clone().find_map(|held| attached(held.subnet.as_ref())).ok_or_else(|| native.incomplete())?;
    let next_hops = addresses.filter_map(|held| held.private_ip_address.as_deref()?.parse::<IpAddr>().ok().filter(|address| address.is_ipv6() || held.primary != Some(false)));
    let owner = native.tag(IpForwarding::MARK).and_then(Owner::parse);
    let (network, next_hops) = (parent_resource_id(&subnet), next_hops.map(NextHop::Address).collect());
    let forwarding = IpForwarding { network, enabled: settings.enable_ip_forwarding == Some(true), marked: owner.is_some(), next_hops };
    Ok((subnet, Observation { owner, ..observed(native, forwarding)? }))
}

async fn forward(account: &Subscription, found: &Observation<IpForwarding>, owner: Option<Uuid>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let change = |native: &mut azure::Resource<Value>| {
        native.properties.get_or_insert_default()["enableIPForwarding"] = owner.is_some().into();
        let tags = native.tags.take().unwrap_or_default().into_iter().filter(|(key, _)| !key.eq_ignore_ascii_case(IpForwarding::MARK));
        native.tags = Some(tags.chain(owner.map(|owner| (IpForwarding::MARK.to_owned(), owner.to_string()))).collect());
        Ok(())
    };
    account.edit(NETWORK_INTERFACES, &found.identity.id, attempt, change).await
}
