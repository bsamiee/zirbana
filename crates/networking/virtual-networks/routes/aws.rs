use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_ec2::types::{self, AttributeBooleanValue, NetworkInterface, ResourceType, RouteOrigin, RouteState, RouteTableAssociation, RouteTableAssociationStateCode};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Provider, ProviderError};

use super::{IpForwarding, Machine, NextHop, Route, RouteChange, RouteTable, TableAttachment, TableIdentity, gateway_prefix};
use crate::networks::Network;
use crate::networks::aws::{Networks, filter, is_owned, missing, once, owner_tags, refused};
use crate::operations::Outcome;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Routes {
    pub networks: Networks,
    pub network: String,
    pub subnet: String,
    pub owner: String,
}

struct Observation {
    table: RouteTable,
    internet: BTreeMap<IpNet, String>,
    is_unassociated: bool,
    inherits_prefix_lists: bool,
}

enum Target {
    Interface(String),
    Peering(String),
    InternetGateway(String),
}

impl Routes {
    pub async fn read(&self) -> Result<RouteTable, ProviderError> { self.observe().await.map(|observation| observation.table) }

    async fn observe(&self) -> Result<Observation, ProviderError> {
        let tables = self.tables().await?;
        let ambiguous = || ProviderError::ambiguous(PROVIDER, &self.subnet);
        let managed = tables.iter().filter(|table| is_owned(table.tags(), &self.owner)).at_most_one().map_err(|_| ambiguous())?;
        let explicit = tables
            .iter()
            .flat_map(|table| table.associations().iter().filter(|association| association.subnet_id() == Some(&self.subnet)).map(move |association| (table, association)))
            .at_most_one()
            .map_err(|_| ambiguous())?;
        let main = tables.iter().filter(|table| is_main(table)).at_most_one().map_err(|_| ambiguous())?;
        let identity = managed.map(table_identity).transpose()?;
        let attached = explicit.map(|(table, association)| table_attachment(table, association)).transpose()?;
        let inherited = main
            .into_iter()
            .flat_map(types::RouteTable::routes)
            .filter(|route| route.origin() != Some(&RouteOrigin::CreateRouteTable) && internet_gateway(route).is_none())
            .filter_map(|native| route(&self.network, native, false).transpose())
            .collect::<Result<_, _>>()?;
        let routes = managed
            .zip(identity.as_ref())
            .into_iter()
            .map(|(table, held)| (table, held.id.as_str(), true))
            .chain(explicit.zip(attached.as_ref()).filter(|(_, link)| identity.as_ref().is_none_or(|held| held.id != link.table)).map(|((table, _), link)| (table, link.table.as_str(), false)))
            .flat_map(|(table, id, is_managed)| table.routes().iter().filter_map(move |native| route(id, native, is_managed).transpose()))
            .collect::<Result<_, _>>()?;
        let mut internet = main.into_iter().flat_map(|table| internet_routes(table, &self.owner)).collect::<Result<BTreeMap<_, _>, _>>()?;
        let occupied = managed.into_iter().flat_map(types::RouteTable::routes).map(|route| destination(route, &self.owner)).collect::<Result<BTreeSet<_>, _>>()?;
        internet.retain(|destination, _| !occupied.contains(&Some(*destination)));
        Ok(Observation {
            table: RouteTable { managed: identity, attached, routes, inherited },
            internet,
            is_unassociated: managed.is_some_and(|table| table.associations().is_empty()),
            inherits_prefix_lists: main.is_some_and(|table| table.routes().iter().any(|native| native.destination_prefix_list_id().is_some())),
        })
    }

    async fn tables(&self) -> Result<Vec<types::RouteTable>, ProviderError> {
        self.networks.client.describe_route_tables().filters(filter("vpc-id", &self.network)).into_paginator().items().send().try_collect().await.map_err(read_error("read VPC route tables"))
    }

    // --- [ROUTES]

    pub(super) async fn update(&self, table: Option<&TableIdentity>, change: RouteChange<'_>, _: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let RouteChange { destination, next_hop, previous } = change;
        let table = table.ok_or_else(|| refused(&self.owner, "the route needs a managed route table"))?;
        let tables = self.tables().await?;
        let native = self.identified(&tables, table)?;
        let observed = find(table, native, destination)?;
        (observed.as_ref() == previous).ok_or_else(|| refused(&self.owner, "the route changed before the request"))?;
        previous.is_none_or(|route| route.managed).ok_or_else(|| refused(&self.owner, "the route belongs to another owner or the VPC's connected prefix"))?;
        let gateway = |held: &types::RouteTable| internet_routes(held, &self.owner).collect::<Result<BTreeMap<_, _>, _>>().map(|mut routes| routes.remove(&destination));
        let target = match (previous, next_hop) {
            (None, None) => return Ok(Outcome::Ready(None)),
            (Some(route), Some(_)) if route.ready && route.next_hop.as_ref() == next_hop => return Ok(Outcome::Ready(observed)),
            (_, Some(NextHop::Address(_) | NextHop::Machine(_) | NextHop::NatGateway(_))) => return Err(refused(&self.owner, "EC2 routes require an interface or peering ID")),
            (_, Some(NextHop::Interface(interface))) => Some(Target::Interface(interface.clone())),
            (_, Some(NextHop::Peering(peering))) => Some(Target::Peering(peering.clone())),
            (Some(_), None) => tables.iter().find(|held| is_main(held)).map(gateway).transpose()?.flatten().map(Target::InternetGateway),
        };
        match target {
            Some(target) => self.write(&table.id, destination, target, previous.is_some() || gateway(native)?.is_some()).await,
            None => {
                let (v4, v6) = blocks(destination);
                let request = self.networks.client.delete_route().route_table_id(&table.id).set_destination_cidr_block(v4).set_destination_ipv6_cidr_block(v6);
                request.customize().config_override(once()).send().await.map(drop).map_err(write_error("delete the subnet route"))
            }
        }?;
        let current = self.tables().await.map_err(ProviderError::unconfirmed)?;
        self.identified(&current, table).and_then(|held| find(table, held, destination)).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    fn identified<'tables>(&self, tables: &'tables [types::RouteTable], table: &TableIdentity) -> Result<&'tables types::RouteTable, ProviderError> {
        let found = tables.iter().find(|found| found.route_table_id() == Some(&table.id) && is_owned(found.tags(), &self.owner));
        found.ok_or_else(|| refused(&self.owner, "the route table identity or owner no longer matches"))
    }

    async fn write(&self, table: &str, destination: IpNet, target: Target, replaces: bool) -> Result<(), ProviderError> {
        let (v4, v6) = blocks(destination);
        let (interface, peering, gateway) = match target {
            Target::Interface(id) => (Some(id), None, None),
            Target::Peering(id) => (None, Some(id), None),
            Target::InternetGateway(id) => (None, None, Some(id)),
        };
        let client = &self.networks.client;
        if replaces {
            let request = client.replace_route().route_table_id(table).set_destination_cidr_block(v4).set_destination_ipv6_cidr_block(v6);
            let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway);
            request.send().await.map(drop).map_err(write_error("replace the subnet route"))
        } else {
            let request = client.create_route().route_table_id(table).set_destination_cidr_block(v4).set_destination_ipv6_cidr_block(v6);
            let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway);
            request.customize().config_override(once()).send().await.map(drop).map_err(write_error("create the subnet route"))
        }
    }

    // --- [TABLES]

    pub(super) async fn create_table(&self, request: Uuid) -> Result<TableIdentity, ProviderError> {
        let created = self
            .networks
            .client
            .create_route_table()
            .client_token(request.to_string())
            .vpc_id(&self.network)
            .tag_specifications(owner_tags(&self.owner, ResourceType::RouteTable, request))
            .send()
            .await
            .map_err(write_error("create the subnet's route table"))?;
        created.route_table().ok_or_else(|| missing(&self.owner)).and_then(table_identity).map_err(ProviderError::unconfirmed)
    }

    pub(super) async fn attach_table(&self, table: &TableIdentity, _: Uuid) -> Result<TableAttachment, ProviderError> {
        let Observation { table: before, internet, is_unassociated, inherits_prefix_lists } = self.observe().await?;
        (before.managed.as_ref() == Some(table)).ok_or_else(|| refused(&self.owner, "the managed route table changed"))?;
        match before.attached {
            Some(held) if held.table == table.id => return Ok(held),
            Some(_) => return Err(refused(&self.owner, "the subnet already has another explicit route table")),
            None => {}
        }
        is_unassociated.ok_or_else(|| refused(&self.owner, "the route table is associated with another subnet or gateway"))?;
        (!inherits_prefix_lists).ok_or_else(|| refused(&self.owner, "associating the table would remove inherited prefix-list routes"))?;
        let ready = before.routes.iter().filter(|route| route.ready).map(|route| route.destination).collect::<BTreeSet<_>>();
        before.inherited.iter().all(|route| ready.contains(&route.destination)).ok_or_else(|| refused(&self.owner, "associating the table would remove inherited routes"))?;
        for (destination, gateway) in internet {
            self.write(&table.id, destination, Target::InternetGateway(gateway), false).await?;
        }
        let associated = self
            .networks
            .client
            .associate_route_table()
            .route_table_id(&table.id)
            .subnet_id(&self.subnet)
            .customize()
            .config_override(once())
            .send()
            .await
            .map_err(write_error("associate the subnet's route table"))?;
        let identity = associated.association_id().ok_or_else(|| missing(&self.owner).unconfirmed())?.to_owned();
        let is_ready = associated.association_state().and_then(|state| state.state()) == Some(&RouteTableAssociationStateCode::Associated);
        Ok(TableAttachment { table: table.id.clone(), identity, ready: is_ready })
    }

    pub(super) async fn detach_table(&self, expected: &TableAttachment, _: Uuid) -> Result<(), ProviderError> {
        let observed = self.read().await?;
        match (observed.attached, observed.managed) {
            (None, _) => Ok(()),
            (Some(held), Some(TableIdentity { id, .. })) if held == *expected && id == held.table => self
                .networks
                .client
                .disassociate_route_table()
                .association_id(&held.identity)
                .customize()
                .config_override(once())
                .send()
                .await
                .map(|_| ())
                .map_err(write_error("detach the route table from the subnet")),
            (Some(_), _) => Err(refused(&self.subnet, "the managed route table attachment changed")),
        }
    }

    pub(super) async fn delete_table(&self, expected: &TableIdentity, _: Uuid) -> Result<(), ProviderError> {
        let observed = self.observe().await?;
        match (observed.table.managed, observed.table.attached) {
            (None, _) => Ok(()),
            (Some(table), None) if table == *expected => {
                observed.is_unassociated.ok_or_else(|| refused(&self.owner, "the managed route table remains associated with another subnet or gateway"))?;
                self.networks.client.delete_route_table().route_table_id(&table.id).customize().config_override(once()).send().await.map(|_| ()).map_err(write_error("delete the managed route table"))
            }
            (Some(_), _) => Err(refused(&self.owner, "the managed route table changed or remains attached")),
        }
    }

    // --- [NEXT_HOPS]

    pub(super) async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let prefix = gateway_prefix(PROVIDER, &self.subnet, machine, gateway, destination)?;
        let interface = self.interface(&gateway.id, machine).await?;
        (interface.source_dest_check() == Some(false)).ok_or_else(|| refused(machine.id, "the gateway interface is not configured to forward traffic"))?;
        let addresses = interface
            .private_ip_address()
            .into_iter()
            .chain(interface.private_ip_addresses().iter().filter_map(|value| value.private_ip_address()))
            .chain(interface.ipv6_address())
            .chain(interface.ipv6_addresses().iter().filter_map(|value| value.ipv6_address()))
            .map(str::parse)
            .collect::<Result<Vec<IpAddr>, _>>()
            .map_err(ProviderError::sdk(PROVIDER, "decode gateway interface addresses"))?;
        addresses.iter().any(|address| prefix.contains(address)).ok_or_else(|| refused(machine.id, "the gateway has no address in this subnet"))?;
        interface.network_interface_id().map(|id| NextHop::Interface(id.to_owned())).ok_or_else(|| missing(machine.id))
    }

    pub(super) async fn ip_forwarding(&self, machine: Machine<'_>) -> Result<IpForwarding, ProviderError> { forwarding(&self.interface(&self.subnet, machine).await?, machine) }

    pub(super) async fn set_ip_forwarding(&self, machine: Machine<'_>, expected: &IpForwarding, enabled: bool) -> Result<IpForwarding, ProviderError> {
        let before = self.ip_forwarding(machine).await?;
        (before == *expected).ok_or_else(|| refused(machine.id, "the interface or forwarding state changed before it was reconciled"))?;
        if before.enabled == enabled {
            return Ok(before);
        }
        if !enabled {
            let tables = self.tables().await?;
            tables
                .iter()
                .flat_map(types::RouteTable::routes)
                .all(|route| route.network_interface_id() != Some(&before.interface) && route.instance_id() != Some(machine.id))
                .ok_or_else(|| refused(machine.id, "a route still uses the forwarding interface"))?;
        }
        self.networks
            .client
            .modify_network_interface_attribute()
            .network_interface_id(&before.interface)
            .source_dest_check(AttributeBooleanValue::builder().value(!enabled).build())
            .send()
            .await
            .map_err(write_error("set the gateway interface's source and destination check"))?;
        self.ip_forwarding(machine).await.map_err(ProviderError::unconfirmed)
    }

    async fn interface(&self, subnet: &str, machine: Machine<'_>) -> Result<NetworkInterface, ProviderError> {
        (machine.identity == machine.id).ok_or_else(|| refused(machine.id, "the instance ID differs from its recorded identity"))?;
        let interfaces: Vec<NetworkInterface> = self
            .networks
            .client
            .describe_network_interfaces()
            .set_filters(Some(vec![filter("attachment.instance-id", machine.id), filter("vpc-id", &self.network), filter("subnet-id", subnet)]))
            .into_paginator()
            .items()
            .send()
            .try_collect()
            .await
            .map_err(read_error("read gateway network interfaces"))?;
        interfaces.into_iter().exactly_one().map_err(|_| refused(machine.id, "the gateway must have exactly one interface in the selected subnet"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn table_identity(table: &types::RouteTable) -> Result<TableIdentity, ProviderError> {
    let id = table.route_table_id().ok_or_else(|| missing("route table"))?.to_owned();
    Ok(TableIdentity { id: id.clone(), identity: id, ready: true })
}

fn table_attachment(table: &types::RouteTable, association: &RouteTableAssociation) -> Result<TableAttachment, ProviderError> {
    let table = table.route_table_id().ok_or_else(|| missing("associated route table"))?.to_owned();
    let identity = association.route_table_association_id().ok_or_else(|| missing(&table))?.to_owned();
    let ready = association.association_state().and_then(|status| status.state()) == Some(&RouteTableAssociationStateCode::Associated);
    Ok(TableAttachment { table, identity, ready })
}

fn is_main(table: &types::RouteTable) -> bool { table.associations().iter().any(|association| association.main() == Some(true)) }

fn internet_gateway(route: &types::Route) -> Option<&str> { route.gateway_id().filter(|id| id.starts_with("igw-")) }

fn internet_routes(table: &types::RouteTable, subject: &str) -> impl Iterator<Item = Result<(IpNet, String), ProviderError>> {
    table.routes().iter().filter_map(move |route| internet_gateway(route).and_then(|gateway| destination(route, subject).map(|found| Some((found?, gateway.to_owned()))).transpose()))
}

fn find(table: &TableIdentity, native: &types::RouteTable, destination: IpNet) -> Result<Option<Route>, ProviderError> {
    let routes = native.routes().iter().filter_map(|found| route(&table.id, found, true).transpose()).collect::<Result<Vec<_>, _>>()?;
    routes.into_iter().filter(|found| found.destination == destination).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, format_args!("{}/{destination}", table.id)))
}

fn blocks(destination: IpNet) -> (Option<String>, Option<String>) {
    match destination {
        IpNet::V4(prefix) => (Some(prefix.to_string()), None),
        IpNet::V6(prefix) => (None, Some(prefix.to_string())),
    }
}

fn route(table: &str, native: &types::Route, managed: bool) -> Result<Option<Route>, ProviderError> {
    Ok(destination(native, table)?.filter(|_| internet_gateway(native).is_none()).map(|destination| {
        let identity = format!("{table}/{destination}");
        Route {
            destination,
            id: identity.clone(),
            identity,
            revision: None,
            next_hop: native.vpc_peering_connection_id().map(|id| NextHop::Peering(id.to_owned())).or_else(|| native.network_interface_id().map(|id| NextHop::Interface(id.to_owned()))),
            managed: managed && native.origin() == Some(&RouteOrigin::CreateRoute),
            ready: native.state() == Some(&RouteState::Active),
        }
    }))
}

fn destination(route: &types::Route, subject: &str) -> Result<Option<IpNet>, ProviderError> {
    match (route.destination_cidr_block(), route.destination_ipv6_cidr_block(), route.destination_prefix_list_id()) {
        (Some(prefix), None, None) | (None, Some(prefix), None) => prefix.parse().map(Some).map_err(ProviderError::sdk(PROVIDER, "decode a route's range")),
        (None, None, Some(_)) => Ok(None),
        _ => Err(missing(subject)),
    }
}

fn forwarding(interface: &NetworkInterface, machine: Machine<'_>) -> Result<IpForwarding, ProviderError> {
    let (id, is_checked) = interface.network_interface_id().zip(interface.source_dest_check()).ok_or_else(|| missing(machine.id))?;
    Ok(IpForwarding { interface: id.to_owned(), enabled: !is_checked })
}
