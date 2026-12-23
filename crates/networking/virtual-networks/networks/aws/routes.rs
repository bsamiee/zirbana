use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::types::{self, AttributeBooleanValue, NetworkInterface, ResourceType, RouteOrigin, RouteState, RouteTableAssociationStateCode};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Operation, Provider, ProviderError};

use super::{Networks, PROVIDER, filter, is_owned, missing, owner_tags, refused};
use crate::networks::{Network, Outcome};
use crate::routes::{IpForwarding, Machine, NextHop, Route, RouteProvider, RouteTable, TableAttachment, TableIdentity, gateway_prefix};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct SubnetRoutes {
    pub networks: Networks,
    pub network: String,
    pub subnet: String,
    pub owner: String,
}

struct Tables(Vec<types::RouteTable>);

impl Tables {
    fn main(&self) -> impl Iterator<Item = &types::RouteTable> { self.0.iter().filter(|table| table.associations().iter().any(|association| association.main() == Some(true))) }

    fn managed(&self, owner: &str) -> Result<Option<&types::RouteTable>, ProviderError> {
        self.0.iter().filter(|table| is_owned(table.tags(), owner)).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, owner))
    }
}

enum Target {
    Interface(String),
    Peering(String),
    InternetGateway(String),
}

#[async_trait(?Send)]
impl RouteProvider for SubnetRoutes {
    fn provider(&self) -> Provider { PROVIDER }

    fn subnet(&self) -> &str { &self.subnet }

    fn has_tables(&self) -> bool { true }

    async fn read(&self) -> Result<RouteTable, ProviderError> {
        let tables = self.tables().await?;
        let managed = tables.managed(&self.owner)?;
        let associated = tables.0.iter().flat_map(|table| table.associations().iter().filter(|held| held.subnet_id() == Some(&self.subnet)).map(move |held| (table, held))).next();
        let attached = associated.map(|(table, association)| {
            let ready = association.association_state().and_then(|status| status.state()) == Some(&RouteTableAssociationStateCode::Associated);
            Ok::<_, ProviderError>(TableAttachment { identity: association.route_table_association_id().ok_or_else(|| missing(&self.subnet))?.to_owned(), table: id_of(table)?, ready })
        });
        let foreign = associated.map(|(table, _)| table).filter(|table| Some(table.route_table_id()) != managed.map(types::RouteTable::route_table_id));
        let inherited = tables.main().flat_map(types::RouteTable::routes).filter(|route| route.origin() != Some(&RouteOrigin::CreateRouteTable));
        Ok(RouteTable {
            managed: managed.map(|table| id_of(table).map(|id| TableIdentity { id: id.clone(), identity: id, ready: true })).transpose()?,
            attached: attached.transpose()?,
            routes: [managed.map(|table| (table, true)), foreign.map(|table| (table, false))]
                .into_iter()
                .flatten()
                .flat_map(|(table, is_managed)| routes(table, is_managed))
                .collect::<Result<_, _>>()?,
            inherited: inherited.filter_map(|native| route(&self.network, native, false).transpose()).collect::<Result<_, _>>()?,
        })
    }

    // --- [ROUTES]

    async fn put(&self, table: Option<&TableIdentity>, current: Option<&Route>, destination: IpNet, next_hop: &NextHop, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let target = match next_hop {
            NextHop::Interface(interface) => Target::Interface(interface.clone()),
            NextHop::Peering(peering) => Target::Peering(peering.clone()),
            NextHop::Address(_) | NextHop::Machine(_) | NextHop::NatGateway(_) => return Err(self.refused("a VPC route needs a network interface or a peering")),
        };
        let (tables, table) = (self.tables().await?, table.ok_or_else(|| missing(&self.owner))?);
        self.route_unchanged(&tables, table, destination, current)?;
        self.write(&tables, &table.id, destination, target).await.map(|()| None)
    }

    async fn remove(&self, table: Option<&TableIdentity>, held: &Route, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (tables, table) = (self.tables().await?, table.ok_or_else(|| missing(&self.owner))?);
        self.route_unchanged(&tables, table, held.destination, Some(held))?;
        let table = &table.id;
        let gateway = tables.main().flat_map(types::RouteTable::routes).find(|native| range(native) == Some(&held.destination.to_string())).and_then(internet_gateway);
        match gateway {
            Some(gateway) => self.write(&tables, table, held.destination, Target::InternetGateway(gateway.to_owned())).await,
            None => {
                let (v4, v6) = blocks(held.destination);
                let request = self.networks.once.delete_route().route_table_id(table).set_destination_cidr_block(v4).set_destination_ipv6_cidr_block(v6);
                request.send().await.map(drop).map_err(write_error("delete the subnet route"))
            }
        }
        .map(|()| None)
    }

    // --- [TABLES]

    async fn create_table(&self, request: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> {
        let creation = self.networks.client.create_route_table().client_token(request.to_string()).vpc_id(&self.network);
        let created = creation.tag_specifications(owner_tags(&self.owner, ResourceType::RouteTable, request)).send().await.map_err(write_error("create the subnet's route table"))?;
        let id = created.route_table().ok_or_else(|| missing(&self.owner)).and_then(id_of).map_err(ProviderError::unconfirmed)?;
        Ok(Outcome::Ready(TableIdentity { id: id.clone(), identity: id, ready: true }))
    }

    async fn attach(&self, table: Option<&TableIdentity>, _: &[Machine<'_>], _: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        let tables = self.tables().await?;
        let id = &table.ok_or_else(|| missing(&self.owner))?.id;
        let managed = tables.managed(&self.owner)?.filter(|managed| managed.route_table_id() == Some(id)).ok_or_else(|| missing(&self.owner))?;
        managed.associations().is_empty().ok_or_else(|| self.refused("the route table is associated with another subnet or gateway"))?;
        let inherits_lists = tables.main().flat_map(types::RouteTable::routes).any(|native| native.destination_prefix_list_id().is_some());
        (!inherits_lists).ok_or_else(|| self.refused("associating the table would remove inherited prefix list routes"))?;
        let RouteTable { routes, inherited, .. } = self.read().await?;
        let ready = routes.iter().filter(|route| route.ready).map(|route| route.destination).collect::<BTreeSet<_>>();
        inherited.iter().all(|route| ready.contains(&route.destination)).ok_or_else(|| self.refused("associating the table would remove inherited routes"))?;
        let occupied = managed.routes().iter().filter_map(range).collect::<BTreeSet<_>>();
        for native in tables.main().flat_map(types::RouteTable::routes) {
            if let Some((destination, gateway)) = destination(native, id)?.zip(internet_gateway(native))
                && !occupied.contains(destination.to_string().as_str())
            {
                self.write(&tables, id, destination, Target::InternetGateway(gateway.to_owned())).await?;
            }
        }
        let request = self.networks.once.associate_route_table().route_table_id(id).subnet_id(&self.subnet);
        let associated = request.send().await.map_err(write_error("associate the subnet's route table"))?;
        let is_associated = associated.association_state().and_then(|state| state.state()) == Some(&RouteTableAssociationStateCode::Associated);
        Ok(Outcome::Ready(TableAttachment { identity: associated.association_id.ok_or_else(|| missing(&self.subnet).unconfirmed())?, table: id.clone(), ready: is_associated }))
    }

    async fn detach_table(&self, held: &TableAttachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = self.networks.once.disassociate_route_table().association_id(&held.identity);
        request.send().await.map(|_| None).map_err(write_error("detach the route table from the subnet"))
    }

    async fn delete_table(&self, table: &TableIdentity, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = self.networks.once.delete_route_table().route_table_id(&table.id);
        request.send().await.map(|_| None).map_err(write_error("delete the managed route table"))
    }

    // --- [NEXT_HOPS]

    async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let prefix = gateway_prefix(self, machine, gateway, destination)?;
        let interface = self.interface(&gateway.id, machine).await?;
        (interface.source_dest_check() == Some(false)).ok_or_else(|| refused(machine.id, "the gateway interface is not configured to forward traffic"))?;
        let private = interface.private_ip_addresses().iter().filter_map(|value| value.private_ip_address());
        let addresses = private.chain(interface.ipv6_addresses().iter().filter_map(|value| value.ipv6_address())).map(str::parse).collect::<Result<Vec<IpAddr>, _>>();
        let is_within = addresses.map_err(ProviderError::sdk(PROVIDER, "decode gateway interface addresses"))?.iter().any(|address| prefix.contains(address));
        is_within.ok_or_else(|| refused(machine.id, "the gateway has no address in this subnet"))?;
        interface.network_interface_id().map(|id| NextHop::Interface(id.to_owned())).ok_or_else(|| missing(machine.id))
    }

    async fn ip_forwarding(&self, machine: Machine<'_>) -> Result<Option<IpForwarding>, ProviderError> {
        let interface = self.interface(&self.subnet, machine).await?;
        let (id, is_checked) = interface.network_interface_id().zip(interface.source_dest_check()).ok_or_else(|| missing(machine.id))?;
        Ok(Some(IpForwarding { interface: id.to_owned(), enabled: !is_checked }))
    }

    async fn set_ip_forwarding(&self, machine: Machine<'_>, held: &IpForwarding, enabled: bool) -> Result<(), ProviderError> {
        if !enabled {
            let tables = self.tables().await?;
            let is_used = tables.0.iter().flat_map(types::RouteTable::routes).any(|route| route.network_interface_id() == Some(&held.interface) || route.instance_id() == Some(machine.id));
            (!is_used).ok_or_else(|| refused(machine.id, "a route still uses the forwarding interface"))?;
        }
        let checked = AttributeBooleanValue::builder().value(!enabled).build();
        let request = self.networks.client.modify_network_interface_attribute().network_interface_id(&held.interface).source_dest_check(checked);
        request.send().await.map(drop).map_err(write_error("set the gateway interface's source and destination check"))
    }
}

impl SubnetRoutes {
    async fn tables(&self) -> Result<Tables, ProviderError> { self.networks.route_tables(&self.network).await.map(Tables) }

    fn route_unchanged(&self, tables: &Tables, table: &TableIdentity, destination: IpNet, expected: Option<&Route>) -> Result<(), ProviderError> {
        let managed = tables.managed(&self.owner)?.filter(|managed| managed.route_table_id() == Some(&table.id)).ok_or_else(|| missing(&self.owner))?;
        let observed = routes(managed, true).filter_ok(|route| route.destination == destination).collect::<Result<Vec<_>, _>>()?;
        observed.iter().eq(expected).ok_or_else(|| self.refused("the route changed before the request"))
    }

    async fn write(&self, tables: &Tables, table: &str, destination: IpNet, target: Target) -> Result<(), ProviderError> {
        let (v4, v6) = blocks(destination);
        let (interface, peering, gateway) = match target {
            Target::Interface(id) => (Some(id), None, None),
            Target::Peering(id) => (None, Some(id), None),
            Target::InternetGateway(id) => (None, None, Some(id)),
        };
        let held = tables.0.iter().filter(|held| held.route_table_id() == Some(table)).flat_map(types::RouteTable::routes);
        let is_held = held.map(|native| self::destination(native, table)).collect::<Result<Vec<_>, _>>()?.contains(&Some(destination));
        if is_held {
            let request = self.networks.client.replace_route().route_table_id(table).set_destination_cidr_block(v4).set_destination_ipv6_cidr_block(v6);
            let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway);
            request.send().await.map(drop).map_err(write_error("replace the subnet route"))
        } else {
            let request = self.networks.once.create_route().route_table_id(table).set_destination_cidr_block(v4).set_destination_ipv6_cidr_block(v6);
            let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway);
            request.send().await.map(drop).map_err(write_error("create the subnet route"))
        }
    }

    async fn interface(&self, subnet: &str, machine: Machine<'_>) -> Result<NetworkInterface, ProviderError> {
        (machine.identity == machine.id).ok_or_else(|| refused(machine.id, "the instance ID differs from its recorded identity"))?;
        let filters = [("attachment.instance-id", machine.id), ("vpc-id", &self.network), ("subnet-id", subnet)].map(|(name, value)| filter(name, value)).to_vec();
        let interfaces = self.networks.client.describe_network_interfaces().set_filters(Some(filters)).into_paginator().items().send().try_collect().await;
        let interfaces = interfaces.map_err(read_error("read gateway network interfaces"))?;
        interfaces.into_iter().exactly_one().map_err(|_| refused(machine.id, "the gateway must have exactly one interface in the selected subnet"))
    }
}

impl Networks {
    pub(super) async fn route_tables(&self, network: &str) -> Result<Vec<types::RouteTable>, ProviderError> {
        let request = self.client.describe_route_tables().filters(filter("vpc-id", network)).into_paginator().items();
        request.send().try_collect().await.map_err(read_error("read VPC route tables"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn id_of(table: &types::RouteTable) -> Result<String, ProviderError> { table.route_table_id().map(str::to_owned).ok_or_else(|| missing("a route table")) }

fn internet_gateway(route: &types::Route) -> Option<&str> { route.gateway_id().filter(|id| id.starts_with("igw-")) }

fn range(route: &types::Route) -> Option<&str> { route.destination_cidr_block().or(route.destination_ipv6_cidr_block()) }

fn blocks(destination: IpNet) -> (Option<String>, Option<String>) {
    match destination {
        IpNet::V4(prefix) => (Some(prefix.to_string()), None),
        IpNet::V6(prefix) => (None, Some(prefix.to_string())),
    }
}

fn routes(table: &types::RouteTable, managed: bool) -> impl Iterator<Item = Result<Route, ProviderError>> {
    table.routes().iter().filter_map(move |native| route(table.route_table_id().unwrap_or_default(), native, managed).transpose())
}

fn route(table: &str, native: &types::Route, managed: bool) -> Result<Option<Route>, ProviderError> {
    Ok(destination(native, table)?.filter(|_| internet_gateway(native).is_none()).map(|destination| {
        let identity = format!("{table}/{destination}");
        let peering = native.vpc_peering_connection_id().map(|id| NextHop::Peering(id.to_owned()));
        Route {
            destination,
            id: identity.clone(),
            identity,
            revision: None,
            next_hop: peering.or_else(|| native.network_interface_id().map(|id| NextHop::Interface(id.to_owned()))),
            managed: managed && native.origin() == Some(&RouteOrigin::CreateRoute),
            ready: native.state() == Some(&RouteState::Active),
        }
    }))
}

fn destination(route: &types::Route, subject: &str) -> Result<Option<IpNet>, ProviderError> {
    match (range(route), route.destination_prefix_list_id()) {
        (Some(prefix), _) => prefix.parse().map(Some).map_err(ProviderError::sdk(PROVIDER, "decode a route's range")),
        (None, Some(_)) => Ok(None),
        (None, None) => Err(missing(subject)),
    }
}
