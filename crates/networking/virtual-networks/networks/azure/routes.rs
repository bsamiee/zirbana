use core::{future::ready, mem, net::IpAddr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join_all, stream::BoxStream};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, Reference, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Resource, Submission, SyncStatus, azure};

use super::{NETWORKS, PROVIDER, VirtualMachine, attach, attached, observed, owner_of, parent_resource_id, sibling_resource_id};
use crate::networks::{check_unused, part_name};
use crate::resources::{IpForwarding, IpForwardingRequest, NextHop, Route, RouteChange, RouteTable, RouteTableRequest};

// --- [VALUES] --------------------------------------------------------------------------

const TABLES: ResourceType = ResourceType { name: "routeTables", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Table {
    resource_guid: Option<String>,
    #[serde(default)]
    routes: Vec<azure::Resource<TableRoute>>,
    #[serde(default)]
    subnets: Vec<Reference>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TableRoute {
    address_prefix: Option<String>,
    next_hop_ip_address: Option<String>,
    next_hop_type: Option<String>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Kind<Subscription> for RouteTable {
    type Native = azure::Resource<Table>;

    const ENDPOINT: ResourceType = TABLES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn id(account: &Subscription, _: &RouteTableRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling_resource_id(account, TABLES, owner).map(Some) }

    fn observe(_: &Subscription, native: azure::Resource<Table>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, table) = native.into_parts()?;
        let subnets = table.subnets.iter().filter_map(|subnet| attached(Some(subnet))).collect::<BTreeSet<_>>();
        let network = subnets.first().map_or_default(|subnet| parent_resource_id(subnet));
        observed(native, table.resource_guid, Self { network, subnets, routes: table.routes.iter().filter_map(route).collect(), inherited: BTreeSet::new() })
    }

    async fn create(account: &Subscription, wanted: RouteTableRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&wanted, owner, json!({ "properties": { "routes": table_routes(&wanted, owner, Vec::new())? } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &RouteTableRequest<'_>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let (id, owner) = (&found.identity.id, PROVIDER.owner(found)?);
        let joined = found.clone().map(|table| Self { subnets: BTreeSet::from([wanted.subnet.to_owned()]), ..table });
        if Self::compare(&joined, wanted, ()).status() == SyncStatus::Synced {
            return attach(account, |held| &mut held.route_table, wanted.subnet, id, true, attempt).await;
        }
        let change = |native: &mut azure::Resource<Table>| {
            let routes = &mut native.properties.get_or_insert_default().routes;
            *routes = table_routes(wanted, owner, mem::take(routes))?;
            Ok(())
        };
        account.edit(TABLES, id, attempt, change).await
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Operation, ProviderError> {
        match found.observed.subnets.first() {
            Some(subnet) => attach(account, |held| &mut held.route_table, subnet, &found.identity.id, false, attempt).await,
            None => Natives::<azure::Resource<Table>>::erase(account, TABLES, found, attempt).await,
        }
    }
}

fn route(native: &azure::Resource<TableRoute>) -> Option<Route> {
    let (held, id) = (native.properties.as_ref()?, native.id.clone()?);
    let owned = owner_of(&id).is_some();
    let next_hop = held.next_hop_ip_address.as_deref().and_then(|address| address.parse().ok()).map(NextHop::Address);
    Some(Route { destination: held.address_prefix.as_deref()?.parse().ok()?, id, next_hop, owned, ready: native.condition() == Condition::Ready })
}

fn table_routes(request: &RouteTableRequest<'_>, owner: Uuid, natives: Vec<azure::Resource<TableRoute>>) -> Result<Vec<azure::Resource<TableRoute>>, ProviderError> {
    let table = RouteTable { network: request.network.to_owned(), subnets: BTreeSet::new(), routes: natives.iter().filter_map(route).collect(), inherited: BTreeSet::new() };
    let changes = table.changes(request).collect::<Vec<_>>();
    let is_left = |native: &azure::Resource<TableRoute>| {
        changes.iter().any(|change| matches!(change, RouteChange::Delete(route) | RouteChange::Write { former: Some(route), .. } if native.id.as_ref() == Some(&route.id)))
    };
    let written = changes.iter().filter_map(|change| if let RouteChange::Write { destination, next_hop, .. } = change { Some((destination, next_hop)) } else { None });
    let written = written.map(|(destination, next_hop)| {
        let address = next_hop.try_as_address_ref().ok_or_else(|| PROVIDER.refuse(destination, Refusal::Unsupported("a route needs an appliance address")))?;
        let (address_prefix, next_hop_ip_address) = (Some(destination.to_string()), Some(address.to_string()));
        let properties = TableRoute { address_prefix, next_hop_ip_address, next_hop_type: Some("VirtualAppliance".to_owned()), ..TableRoute::default() };
        Ok(azure::Resource { name: Some(part_name(owner, destination)), properties: Some(properties), ..azure::Resource::<TableRoute>::default() })
    });
    let written = written.collect::<Result<Vec<_>, ProviderError>>()?;
    Ok(natives.into_iter().filter(|native| !is_left(native)).chain(written).collect())
}

// --- [IP_FORWARDING]

#[async_trait]
impl Kind<Subscription> for IpForwarding {
    type Native = azure::Resource<NetworkInterface>;

    const ENDPOINT: ResourceType = NETWORK_INTERFACES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<NetworkInterface>, ProviderError>> {
        let forwards = |native: &azure::Resource<NetworkInterface>| ready(native.properties.as_ref().is_some_and(|held| held.enable_ip_forwarding == Some(true)));
        account.resources(NETWORK_INTERFACES).try_filter(forwards).boxed()
    }

    fn observe(_: &Subscription, native: azure::Resource<NetworkInterface>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, settings) = native.into_parts()?;
        let network = place(&settings).map(|subnet| parent_resource_id(&subnet)).ok_or_else(|| native.incomplete())?;
        let addresses = settings.ip_configurations.iter().filter_map(|held| held.properties.as_ref());
        let next_hops = addresses.filter_map(|held| held.private_ip_address.as_deref()?.parse::<IpAddr>().ok().filter(|address| address.is_ipv6() || held.primary != Some(false)));
        let owner = native.tag(Self::MARK).and_then(Owner::parse);
        let forwarding = Self { network, enabled: settings.enable_ip_forwarding == Some(true), marked: owner.is_some(), next_hops: next_hops.map(NextHop::Address).collect() };
        let guid = settings.rest.get("resourceGuid").and_then(Value::as_str).map(str::to_owned);
        Ok(Observation { owner, ..observed(native, guid, forwarding)? })
    }

    async fn find_order(account: &Subscription, IpForwardingRequest { subnet, machine, .. }: &IpForwardingRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let Some(native) = Natives::<azure::Resource<VirtualMachine>>::fetch(account, VIRTUAL_MACHINES, &machine.identity.id).await? else { return Ok(None) };
        let (native, VirtualMachine { vm_id, network_profile }) = native.into_parts()?;
        let (immutable, profile) = vm_id.zip(network_profile).ok_or_else(|| native.incomplete())?;
        let is_recorded = immutable.eq_ignore_ascii_case(&machine.identity.immutable);
        let interfaces = profile.network_interfaces.into_iter().filter(|_| is_recorded).filter_map(|interface| interface.id);
        let held = join_all(interfaces.map(async |interface| Self::fetch(account, &interface).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let inside = held.into_iter().flatten().filter(|native| native.properties.as_ref().and_then(place).as_deref() == Some(*subnet));
        let found = inside.map(|native| Self::observe(account, native, &())).collect::<Result<Vec<_>, _>>()?;
        Ok(found.into_iter().max_by_key(|found| (found.observed.enabled, found.is_owned_by(owner))))
    }

    async fn create(_: &Subscription, IpForwardingRequest { machine, .. }: IpForwardingRequest<'_>, _: Uuid) -> Result<Submission, ProviderError> {
        Err(PROVIDER.refuse(&machine.identity.id, Refusal::State("the recorded machine has no network interface in the subnet")))
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &IpForwardingRequest<'_>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let owner = wanted.machine.owner.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Foreign))?;
        forward(account, found, Some(owner), attempt).await
    }

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> { check_unused(account, found).await }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Operation, ProviderError> { forward(account, found, None, attempt).await }
}

fn place(settings: &NetworkInterface) -> Option<String> { settings.ip_configurations.iter().find_map(|held| attached(held.properties.as_ref()?.subnet.as_ref())) }

async fn forward(account: &Subscription, found: &Observation<IpForwarding>, owner: Option<Uuid>, attempt: Uuid) -> Result<Operation, ProviderError> {
    let change = |native: &mut azure::Resource<NetworkInterface>| {
        let settings = native.properties.as_mut().ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        settings.enable_ip_forwarding = Some(owner.is_some());
        let tags = native.tags.take().unwrap_or_default().into_iter().filter(|(key, _)| !key.eq_ignore_ascii_case(IpForwarding::MARK));
        native.tags = Some(tags.chain(owner.map(|owner| (IpForwarding::MARK.to_owned(), owner.to_string()))).collect());
        Ok(())
    };
    account.edit(NETWORK_INTERFACES, &found.identity.id, attempt, change).await
}
