use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_ec2::types::{self, AttributeBooleanValue, ResourceType, RouteOrigin, RouteState, RouteTableAssociationStateCode};
use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::aws::write_error;
use zirbana_accounts::{Observation, Owner, ProviderError, Submission};

use super::{Networks, PROVIDER, Request, done, filter, marks, missing, owner};
use crate::networks::Machine;
use crate::resources::{IpForwarding, NextHop, Resource, Route, RouteTable};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const INTERNET: IpNet = IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    // --- [TABLES]

    pub(super) async fn route_table(&self, request: &Request<'_>, subnet: &str) -> Result<Option<Observation<Resource>>, ProviderError> {
        let tables = self.route_tables(vec![filter("vpc-id", request.network_id())]).await?;
        let is_own = |table: &&types::RouteTable| owner(table.tags()) == Some(Owner::Request(request.owner));
        let marked = PROVIDER.unique(request.lookup(), tables.iter().filter(is_own))?;
        let held = marked.or_else(|| tables.iter().find(|table| is_associated(table, subnet)));
        held.map(|native| table(native, main_table(&tables))).transpose()
    }

    pub(super) async fn put_routes(
        &self,
        request: &Request<'_>,
        subnet: &str,
        routes: &BTreeMap<IpNet, Option<NextHop>>,
        found: Option<&Observation<Resource>>,
        id: Uuid,
    ) -> Result<Submission, ProviderError> {
        let network = request.network_id();
        let tables = self.route_tables(vec![filter("vpc-id", network)]).await?;
        let main = main_table(&tables).ok_or_else(|| missing(network))?;
        let held = found.and_then(|found| tables.iter().find(|table| table.route_table_id() == Some(&found.identity.id)));
        let is_attached = held.is_some_and(|table| is_associated(table, subnet));
        let added = main.routes().iter().filter(|route| route.origin() != Some(&RouteOrigin::CreateRouteTable));
        let (carried, others): (Vec<_>, Vec<_>) = added.partition(|route| matches!(next_hop(route), Some(NextHop::InternetGateway(_))));
        let is_kept = |route: &&types::Route| destination(route).is_some_and(|destination| routes.get(&destination).is_some_and(Option::is_some));
        (is_attached || others.iter().all(is_kept)).ok_or_else(|| PROVIDER.refuse(subnet, "associating its own route table would remove inherited routes"))?;
        let table = match held.and_then(types::RouteTable::route_table_id) {
            Some(table) => table.to_owned(),
            None => {
                let creation = self.once.create_route_table().client_token(id.to_string()).vpc_id(network).tag_specifications(marks(request.owner, ResourceType::RouteTable));
                let created = creation.send().await.map_err(write_error("create the subnet's route table"))?;
                created.route_table.and_then(|table| table.route_table_id).ok_or_else(|| missing(request.owner).unconfirmed())?
            }
        };
        let own = held.into_iter().flat_map(types::RouteTable::routes).filter(|route| route.origin() == Some(&RouteOrigin::CreateRoute));
        let withdrawn = own.filter_map(destination).map(|destination| (destination, None));
        let inherited = carried.into_iter().filter_map(|route| Some((destination(route)?, next_hop(route))));
        let stated = routes.iter().filter(|(_, hop)| hop.is_some()).map(|(destination, hop)| (*destination, hop.clone()));
        let wanted = BTreeMap::from_iter(withdrawn.chain(inherited).chain(stated));
        for (destination, hop) in wanted {
            let current = held.and_then(|held| route_at(held, destination));
            match (current, hop) {
                (Some(route), Some(hop)) if route.state() == Some(&RouteState::Active) && next_hop(route).as_ref() == Some(&hop) => {}
                (current, Some(hop)) => self.write_route(&table, destination, &hop, current.is_some()).await?,
                (_, None) => {
                    let (ipv4, ipv6) = blocks(destination);
                    let deletion = self.once.delete_route().route_table_id(&table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
                    done(deletion.send().await, &["InvalidRoute.NotFound"], "delete the subnet route")?;
                }
            }
        }
        if !is_attached {
            let association = self.once.associate_route_table().route_table_id(&table).subnet_id(subnet).send().await;
            association.map_err(write_error("associate the subnet's route table"))?;
        }
        Ok(Submission::new(table, None))
    }

    pub(super) async fn write_route(&self, table: &str, destination: IpNet, hop: &NextHop, is_held: bool) -> Result<(), ProviderError> {
        let (ipv4, ipv6) = blocks(destination);
        let (interface, peering) = (hop.try_as_interface_ref().cloned(), hop.try_as_peering_ref().cloned());
        let (gateway, nat) = (hop.try_as_internet_gateway_ref().cloned(), hop.try_as_nat_gateway_ref().cloned());
        if is_held {
            let request = self.once.replace_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
            let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway).set_nat_gateway_id(nat);
            request.send().await.map(drop).map_err(write_error("replace the route"))
        } else {
            let request = self.once.create_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
            let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway).set_nat_gateway_id(nat);
            request.send().await.map(drop).map_err(write_error("create the route"))
        }
    }

    pub(super) async fn delete_table(&self, id: &str, _: &RouteTable) -> Result<(), ProviderError> {
        let held = self.route_tables(vec![filter("route-table-id", id)]).await?;
        for association in held.iter().flat_map(types::RouteTable::associations).filter_map(|association| association.route_table_association_id()) {
            done(self.once.disassociate_route_table().association_id(association).send().await, &["InvalidAssociationID.NotFound"], "detach the route table")?;
        }
        done(self.once.delete_route_table().route_table_id(id).send().await, &["InvalidRouteTableID.NotFound"], "delete the route table")
    }

    // --- [IP_FORWARDING]

    pub(super) async fn ip_forwarding(&self, network: &str, subnet: &str, machine: &Machine) -> Result<Observation<Resource>, ProviderError> {
        let id = machine.identity.id.as_str();
        let found = self.interfaces(vec![filter("attachment.instance-id", id), filter("vpc-id", network), filter("subnet-id", subnet)]).await?;
        let interface = PROVIDER.unique(id, found)?.ok_or_else(|| PROVIDER.refuse(id, "the machine has no network interface in the subnet"))?;
        let (interface, is_checked) = interface.network_interface_id().zip(interface.source_dest_check()).ok_or_else(|| missing(id))?;
        let forwarding = IpForwarding { network: network.to_owned(), enabled: !is_checked, next_hops: BTreeSet::from([NextHop::Interface(interface.to_owned())]) };
        Ok(Observation::new(interface, interface, None, true, forwarding.into()))
    }

    pub(super) async fn forward(&self, found: Option<&Observation<Resource>>, enabled: bool) -> Result<Submission, ProviderError> {
        let interface = found.map(|found| found.identity.id.as_str()).ok_or_else(|| missing("a gateway's network interface"))?;
        let network = found.and_then(|found| found.observed.try_as_ip_forwarding_ref()).map_or_default(|forwarding| forwarding.network.as_str());
        let tables = if enabled { Vec::new() } else { self.route_tables(vec![filter("vpc-id", network)]).await? };
        let is_used = tables.iter().flat_map(types::RouteTable::routes).any(|route| route.network_interface_id() == Some(interface));
        (!is_used).ok_or_else(|| PROVIDER.refuse(interface, "a route still leads to the interface"))?;
        let checked = AttributeBooleanValue::builder().value(!enabled).build();
        let request = self.once.modify_network_interface_attribute().network_interface_id(interface).source_dest_check(checked);
        request.send().await.map_err(write_error("set the interface's source and destination check"))?;
        Ok(Submission::new(interface, None))
    }
}

pub(super) fn table(native: &types::RouteTable, main: Option<&types::RouteTable>) -> Result<Observation<Resource>, ProviderError> {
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
    let opens = main.into_iter().flat_map(types::RouteTable::routes).filter(|route| matches!(next_hop(route), Some(NextHop::InternetGateway(_))));
    let is_carried = opens.filter_map(destination).all(|destination| route_at(native, destination).is_some());
    let is_associated = native.associations().iter().all(|held| held.association_state().and_then(|state| state.state()) == Some(&RouteTableAssociationStateCode::Associated));
    let table = RouteTable {
        network: network.to_owned(),
        subnets: native.associations().iter().filter_map(|association| association.subnet_id.clone()).collect(),
        routes: routes.into_iter().filter_map(read).collect(),
        inherited: inherited.into_iter().filter_map(read).collect(),
    };
    Ok(Observation::new(id, id, owner(native.tags()), is_associated && is_carried, table.into()))
}

pub(super) fn main_table(tables: &[types::RouteTable]) -> Option<&types::RouteTable> { tables.iter().find(|table| table.associations().iter().any(|association| association.main() == Some(true))) }

pub(super) fn route_at(table: &types::RouteTable, at: IpNet) -> Option<&types::Route> { table.routes().iter().find(|route| destination(route) == Some(at)) }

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
