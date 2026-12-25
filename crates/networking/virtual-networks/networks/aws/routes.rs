use core::future::ready;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, AttributeBooleanValue, NetworkInterface, ResourceType, RouteOrigin, RouteState, RouteTableAssociationStateCode};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native, filter, made, observation, owner_tags};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, ProviderError, Replay, Scope, Submission, Supplier};

use super::{PROVIDER, missing};
use crate::resources::{Forwarder, IpForwarding, NextHop, Route, RouteTable, Routing};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const INTERNET: IpNet = IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<RouteTable> for Account {
    fn list(&self) -> Discovery<'_, RouteTable> {
        self.discover(|config| {
            let listed = stream::once(async move { types::RouteTable::list(&Client::new(&config), None).try_collect::<Vec<_>>().await });
            let described = listed.map_ok(|tables| {
                let described = tables.iter().map(|native| table(native, main_table(tables.iter().filter(|other| other.vpc_id() == native.vpc_id()))));
                stream::iter(described.collect_vec())
            });
            described.try_flatten().boxed()
        })
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn recover(&self, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<RouteTable>>, ProviderError> {
        let tables = within(&Client::new(self.config()), wanted.network).await?;
        let marked = PROVIDER.unique(owner, tables.iter().filter(|table| ec2::owner(table.tags()) == Some(Owner::Request(owner))))?;
        let held = marked.or_else(|| tables.iter().find(|table| is_associated(table, wanted.subnet)));
        held.map(|native| table(native, main_table(&tables))).transpose()
    }

    async fn create(&self, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let tables = within(&Client::new(self.config()), wanted.network).await?;
        let main = main_table(&tables).ok_or_else(|| missing(wanted.network))?;
        let added = main.routes().iter().filter(|route| route.origin() != Some(&RouteOrigin::CreateRouteTable) && !is_carried(route));
        let is_kept = |route: &types::Route| destination(route).is_some_and(|destination| wanted.routes.get(&destination).is_some_and(Option::is_some));
        added.into_iter().all(is_kept).ok_or_else(|| PROVIDER.refuse(wanted.subnet, "associating its own route table would remove inherited routes"))?;
        let creation = self.writer(self.location()).create_route_table().vpc_id(wanted.network).tag_specifications(owner_tags(ResourceType::RouteTable, owner));
        made(creation.send().await.map_err(write_error("create the subnet's route table"))?.route_table.and_then(|table| table.route_table_id), owner)
    }

    async fn mark(&self, found: &Observation<RouteTable>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.tag_owner(found, owner).await.map(|()| None) }

    async fn apply(&self, found: &Observation<RouteTable>, wanted: &Routing<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (found.identity.id.as_str(), self.writer(&found.location));
        let tables = within(&Client::new(self.config()), wanted.network).await?;
        let native = tables.iter().find(|table| table.route_table_id() == Some(id)).ok_or_else(|| missing(id))?;
        let carried = main_table(&tables).into_iter().flat_map(types::RouteTable::routes).filter(|route| is_carried(route));
        let withdrawn = native.routes().iter().filter(|route| route.origin() == Some(&RouteOrigin::CreateRoute)).filter_map(destination).map(|destination| (destination, None));
        let carried = carried.filter_map(|route| Some((destination(route)?, next_hop(route))));
        let stated = wanted.routes.iter().filter(|(_, hop)| hop.is_some()).map(|(destination, hop)| (*destination, hop.clone()));
        let routes = BTreeMap::from_iter(withdrawn.chain(carried).chain(stated));
        for (destination, hop) in routes {
            match (route_at(native, destination), hop) {
                (Some(route), Some(hop)) if route.state() == Some(&RouteState::Active) && next_hop(route).as_ref() == Some(&hop) => {}
                (current, Some(hop)) => write(&client, id, destination, &hop, current.is_some()).await?,
                (_, None) => {
                    let (ipv4, ipv6) = blocks(destination);
                    let deletion = client.delete_route().route_table_id(id).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
                    deletion.send().await.map_err(write_error("delete the subnet route"))?;
                }
            }
        }
        if !is_associated(native, wanted.subnet) {
            client.associate_route_table().route_table_id(id).subnet_id(wanted.subnet).send().await.map_err(write_error("associate the subnet's route table"))?;
        }
        Ok(None)
    }

    async fn delete(&self, found: &Observation<RouteTable>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (found.identity.id.as_str(), self.writer(&found.location));
        let held = types::RouteTable::list(&client, Some(vec![filter("route-table-id", id)])).try_collect::<Vec<_>>().await?;
        for association in held.iter().flat_map(types::RouteTable::associations).filter_map(|association| association.route_table_association_id()) {
            client.disassociate_route_table().association_id(association).send().await.map_err(write_error("detach the route table"))?;
        }
        client.delete_route_table().route_table_id(id).send().await.map(|_| None).map_err(write_error("delete the route table"))
    }
}

async fn within(client: &Client, network: &str) -> Result<Vec<types::RouteTable>, ProviderError> { types::RouteTable::list(client, Some(vec![filter("vpc-id", network)])).try_collect().await }

pub(super) async fn write(client: &Client, table: &str, destination: IpNet, hop: &NextHop, is_held: bool) -> Result<(), ProviderError> {
    let (ipv4, ipv6) = blocks(destination);
    let (interface, peering) = (hop.try_as_interface_ref().cloned(), hop.try_as_peering_ref().cloned());
    let (gateway, nat) = (hop.try_as_internet_gateway_ref().cloned(), hop.try_as_nat_gateway_ref().cloned());
    if is_held {
        let request = client.replace_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
        let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway).set_nat_gateway_id(nat);
        request.send().await.map(drop).map_err(write_error("replace the route"))
    } else {
        let request = client.create_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
        let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway).set_nat_gateway_id(nat);
        request.send().await.map(drop).map_err(write_error("create the route"))
    }
}

fn table(native: &types::RouteTable, main: Option<&types::RouteTable>) -> Result<Observation<RouteTable>, ProviderError> {
    let (id, network) = native.route_table_id().zip(native.vpc_id()).ok_or_else(|| missing("a route table"))?;
    let is_inherited = |route: &types::Route| {
        let mirrored = || main.and_then(|main| route_at(main, destination(route)?)).is_some_and(|held| next_hop(held) == next_hop(route));
        route.origin() != Some(&RouteOrigin::CreateRoute) || mirrored()
    };
    let read = |route: &types::Route| {
        let destination = destination(route)?;
        let ready = route.state() == Some(&RouteState::Active);
        Some(Route { destination, id: format!("{id}/{destination}"), next_hop: next_hop(route), owned: !is_inherited(route), ready })
    };
    let (inherited, routes): (Vec<_>, Vec<_>) = native.routes().iter().partition(|route| is_inherited(route));
    let mut carried = main.into_iter().flat_map(types::RouteTable::routes).filter(|route| is_carried(route)).filter_map(destination);
    let is_carried = carried.all(|destination| route_at(native, destination).is_some());
    let is_associated = native.associations().iter().all(|held| held.association_state().and_then(|state| state.state()) == Some(&RouteTableAssociationStateCode::Associated));
    let table = RouteTable {
        network: network.to_owned(),
        subnets: native.associations().iter().filter_map(|association| association.subnet_id.clone()).collect(),
        routes: routes.into_iter().filter_map(read).collect(),
        inherited: inherited.into_iter().filter_map(read).collect(),
    };
    observation(native, is_associated && is_carried, table)
}

pub(super) fn main_table<'table>(tables: impl IntoIterator<Item = &'table types::RouteTable>) -> Option<&'table types::RouteTable> {
    tables.into_iter().find(|table| table.associations().iter().any(|association| association.main() == Some(true)))
}

pub(super) fn route_at(table: &types::RouteTable, at: IpNet) -> Option<&types::Route> { table.routes().iter().find(|route| destination(route) == Some(at)) }

fn is_carried(route: &types::Route) -> bool { matches!(next_hop(route), Some(NextHop::InternetGateway(_))) }

fn is_associated(table: &types::RouteTable, subnet: &str) -> bool { table.associations().iter().any(|association| association.subnet_id() == Some(subnet)) }

fn destination(route: &types::Route) -> Option<IpNet> { route.destination_cidr_block().or(route.destination_ipv6_cidr_block())?.parse().ok() }

fn next_hop(route: &types::Route) -> Option<NextHop> {
    let peering = route.vpc_peering_connection_id().map(str::to_owned).map(NextHop::Peering);
    let interface = || route.network_interface_id().map(str::to_owned).map(NextHop::Interface);
    let nat = || route.nat_gateway_id().map(str::to_owned).map(NextHop::NatGateway);
    let gateway = || route.gateway_id().filter(|id| id.starts_with("igw-")).map(str::to_owned).map(NextHop::InternetGateway);
    peering.or_else(interface).or_else(nat).or_else(gateway)
}

fn blocks(destination: IpNet) -> (Option<String>, Option<String>) {
    match destination {
        IpNet::V4(prefix) => (Some(prefix.to_string()), None),
        IpNet::V6(prefix) => (None, Some(prefix.to_string())),
    }
}

#[async_trait]
impl Supplier<IpForwarding> for Account {
    fn list(&self) -> Discovery<'_, IpForwarding> {
        self.discover(|config| {
            let forwards = |native: &NetworkInterface| ready(native.source_dest_check() == Some(false));
            NetworkInterface::list(&Client::new(&config), None).try_filter(forwards).map(|native| forwarding(&native?)).boxed()
        })
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return Ok(None) };
        lookup
            .select(PROVIDER, self.discover(move |config| NetworkInterface::list(&Client::new(&config), Some(vec![filter("network-interface-id", id)])).map(|native| forwarding(&native?)).boxed()))
            .await
    }

    async fn recover(&self, Forwarder { network, subnet, machine }: &Forwarder<'_>, owner: Uuid) -> Result<Option<Observation<IpForwarding>>, ProviderError> {
        let id = machine.identity.id.as_str();
        let place = vec![filter("attachment.instance-id", id), filter("vpc-id", *network), filter("subnet-id", *subnet)];
        let found = NetworkInterface::list(&Client::new(self.config()), Some(place)).try_collect::<Vec<_>>().await?;
        let found = PROVIDER.unique(id, found)?.map(|native| forwarding(&native)).transpose()?;
        Ok(found.map(|found| Observation { owner: Some(Owner::Request(owner)), ..found }))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<IpForwarding>, _: &Forwarder<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        forward(&self.writer(&found.location), &found.identity.id, true).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<IpForwarding>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = found.identity.id.as_str();
        let tables = within(&Client::new(self.config()), &found.observed.network).await?;
        let is_used = tables.iter().flat_map(types::RouteTable::routes).any(|route| route.network_interface_id() == Some(id));
        (!is_used).ok_or_else(|| PROVIDER.refuse(id, "a route still leads to the interface"))?;
        forward(&self.writer(&found.location), id, false).await.map(|()| None)
    }
}

async fn forward(client: &Client, interface: &str, enabled: bool) -> Result<(), ProviderError> {
    let checked = AttributeBooleanValue::builder().value(!enabled).build();
    let request = client.modify_network_interface_attribute().network_interface_id(interface).source_dest_check(checked);
    request.send().await.map(drop).map_err(write_error("set the interface's source and destination check"))
}

fn forwarding(native: &NetworkInterface) -> Result<Observation<IpForwarding>, ProviderError> {
    let id = native.network_interface_id().unwrap_or_default();
    let (network, is_checked) = native.vpc_id().zip(native.source_dest_check()).ok_or_else(|| missing(id))?;
    let forwarding = IpForwarding { network: network.to_owned(), enabled: !is_checked, next_hops: BTreeSet::from([NextHop::Interface(id.to_owned())]) };
    Ok(Observation::new(id, id, None, true, forwarding))
}
