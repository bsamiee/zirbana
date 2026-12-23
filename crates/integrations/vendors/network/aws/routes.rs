use std::collections::BTreeSet;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::types::{AttributeBooleanValue, NetworkInterface, ResourceType, Route, RouteOrigin, RouteState, RouteTableAssociation, RouteTableAssociationStateCode};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;

use super::{filter, missing, owned, ownership};
use crate::account::{Accounts, Provider};
use crate::errors::{VendorsError, aws_error, aws_mutation, sdk};
use crate::network::{CloudRoute, NextHop, RouteTable, SourceDestinationCheck, TableAttachment, TableIdentity, VirtualMachine};

// --- [OBSERVATION] ---------------------------------------------------------------------

struct TableSnapshot {
    state: RouteTable,
    managed_free: bool,
    main_prefix_lists: bool,
}

pub(crate) async fn observe(accounts: &Accounts, region: &str, parent: &str, subnet: &str, owner: &str) -> Result<RouteTable, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    table_state(&client, parent, subnet, owner).await.map(|snapshot| snapshot.state)
}

async fn table_state(client: &Client, parent: &str, subnet: &str, owner: &str) -> Result<TableSnapshot, VendorsError> {
    let tables = client.describe_route_tables().filters(filter("vpc-id", parent)).into_paginator().items().send().try_collect().await.map_err(aws_error("read VPC route tables"))?;
    let ambiguous = || VendorsError::Ambiguous { provider: Provider::Aws, resource: subnet.to_owned() };
    let managed = tables.iter().filter(|table| owns(table, owner)).at_most_one().map_err(|_| ambiguous())?;
    let explicit = tables
        .iter()
        .flat_map(|table| table.associations().iter().filter(move |association| association.subnet_id() == Some(subnet)).map(move |association| (table, association)))
        .at_most_one()
        .map_err(|_| ambiguous())?;
    let main = tables.iter().filter(|table| table.associations().iter().any(|association| association.main() == Some(true))).at_most_one().map_err(|_| ambiguous())?;
    let id = managed.map(table_identity).transpose()?;
    let attached = explicit.map(|(table, association)| table_attachment(table, association)).transpose()?;
    let inherited = main
        .into_iter()
        .flat_map(aws_sdk_ec2::types::RouteTable::routes)
        .filter(|route| route.origin() != Some(&RouteOrigin::CreateRouteTable))
        .filter_map(|route| destination(route, owner).transpose())
        .collect::<Result<_, _>>()?;
    let routes = managed
        .zip(id.as_ref())
        .into_iter()
        .map(|(table, identity)| (table, identity.id.as_str(), true))
        .chain(
            explicit
                .zip(attached.as_ref())
                .filter(|(_, link)| id.as_ref().is_none_or(|identity| identity.id != link.table))
                .map(|((table, _), link)| (table, link.table.as_str(), false)),
        )
        .flat_map(|(table, table_id, is_managed)| table.routes().iter().filter_map(move |route| route_row(table_id, route, is_managed).transpose()))
        .collect::<Result<_, _>>()?;
    let managed_free = managed.is_some_and(|table| table.associations().is_empty());
    let main_prefix_lists = main.is_some_and(|table| table.routes().iter().any(|route| route.destination_prefix_list_id().is_some()));
    Ok(TableSnapshot { state: RouteTable { managed: id, attached, routes, inherited }, managed_free, main_prefix_lists })
}

fn table_identity(table: &aws_sdk_ec2::types::RouteTable) -> Result<TableIdentity, VendorsError> {
    let identity = table.route_table_id().ok_or_else(|| missing("route table"))?.to_owned();
    Ok(TableIdentity { id: identity.clone(), identity, ready: true })
}

fn table_attachment(table: &aws_sdk_ec2::types::RouteTable, association: &RouteTableAssociation) -> Result<TableAttachment, VendorsError> {
    let table = table.route_table_id().ok_or_else(|| missing("associated route table"))?.to_owned();
    let identity = association.route_table_association_id().ok_or_else(|| missing(&table))?.to_owned();
    let ready = association.association_state().and_then(|status| status.state()) == Some(&RouteTableAssociationStateCode::Associated);
    Ok(TableAttachment { table, identity, ready })
}

fn route_row(table: &str, route: &Route, managed: bool) -> Result<Option<CloudRoute>, VendorsError> {
    let Some(destination) = destination(route, table)? else { return Ok(None) };
    let identity = format!("{table}/{destination}");
    let next_hop = route.vpc_peering_connection_id().map(|id| NextHop::Peering(id.to_owned())).or_else(|| route.network_interface_id().map(|id| NextHop::Interface(id.to_owned())));
    Ok(Some(CloudRoute {
        destination,
        id: identity.clone(),
        identity,
        version: None,
        next_hop,
        managed: managed && route.origin() == Some(&RouteOrigin::CreateRoute),
        ready: route.state() == Some(&RouteState::Active),
    }))
}

fn destination(route: &Route, owner: &str) -> Result<Option<IpNet>, VendorsError> {
    match (route.destination_cidr_block(), route.destination_ipv6_cidr_block(), route.destination_prefix_list_id()) {
        (Some(prefix), None, None) | (None, Some(prefix), None) => prefix.parse().map(Some).map_err(|error| sdk(Provider::Aws, "decode route CIDR")(error)),
        (None, None, Some(_)) => Ok(None),
        _ => Err(missing(owner)),
    }
}

fn owns(table: &aws_sdk_ec2::types::RouteTable, owner: &str) -> bool { owned(table.tags(), owner) }

// --- [TABLES] --------------------------------------------------------------------------

pub(crate) async fn create_table(accounts: &Accounts, region: &str, parent: &str, owner: &str, attempt: Uuid) -> Result<TableIdentity, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let result = client
        .create_route_table()
        .client_token(attempt.to_string())
        .vpc_id(parent)
        .tag_specifications(ownership(owner, ResourceType::RouteTable, attempt))
        .send()
        .await
        .map_err(aws_mutation("create the subnet's route table"))?;
    table_identity(result.route_table().ok_or_else(|| missing(owner))?).map_err(VendorsError::unconfirmed)
}

pub(crate) async fn attach_table(accounts: &Accounts, region: &str, parent: &str, subnet: &str, owner: &str, target: &TableIdentity) -> Result<TableAttachment, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let before = table_state(&client, parent, subnet, owner).await?;
    (before.state.managed.as_ref() == Some(target)).ok_or_else(|| refuse(owner, "the managed route table changed"))?;
    match before.state.attached {
        Some(held) if held.table == target.id => return Ok(held),
        Some(_) => return Err(refuse(owner, "the subnet already has another explicit route table")),
        None => {}
    }
    before.managed_free.ok_or_else(|| refuse(owner, "the route table is associated with another subnet or gateway"))?;
    (!before.main_prefix_lists).ok_or_else(|| refuse(owner, "associating the table would remove inherited prefix-list routes"))?;
    let routes = before.state.routes.iter().filter(|route| route.ready).map(|route| route.destination).collect::<BTreeSet<_>>();
    before.state.inherited.iter().all(|route| routes.contains(route)).ok_or_else(|| refuse(owner, "associating the table would remove inherited routes"))?;
    let result = client
        .associate_route_table()
        .route_table_id(&target.id)
        .subnet_id(subnet)
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(aws_mutation("associate the subnet's route table"))?;
    let identity = result.association_id().ok_or_else(|| missing(owner).unconfirmed())?.to_owned();
    let ready = result.association_state().and_then(|state| state.state()) == Some(&RouteTableAssociationStateCode::Associated);
    Ok(TableAttachment { table: target.id.clone(), identity, ready })
}

pub(crate) async fn detach_table(accounts: &Accounts, region: &str, parent: &str, subnet: &str, owner: &str, expected: &TableAttachment) -> Result<(), VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let observed = table_state(&client, parent, subnet, owner).await?.state;
    match (observed.attached, observed.managed) {
        (None, _) => Ok(()),
        (Some(held), Some(table)) if held.table == table.id => {
            (held == *expected).ok_or_else(|| refuse(subnet, "the managed route table attachment changed"))?;
            client
                .disassociate_route_table()
                .association_id(&held.identity)
                .customize()
                .config_override(once())
                .send()
                .await
                .map(|_| ())
                .map_err(aws_mutation("detach the route table from the subnet"))
        }
        _ => Err(refuse(subnet, "the managed route table attachment changed")),
    }
}

pub(crate) async fn retire_table(accounts: &Accounts, region: &str, parent: &str, subnet: &str, owner: &str, expected: &TableIdentity) -> Result<(), VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let observed = table_state(&client, parent, subnet, owner).await?;
    match (observed.state.managed, observed.state.attached) {
        (None, _) => Ok(()),
        (Some(table), None) if table == *expected => {
            observed.managed_free.ok_or_else(|| refuse(owner, "the managed route table remains associated with another subnet or gateway"))?;
            client
                .delete_route_table()
                .route_table_id(&table.id)
                .customize()
                .config_override(once())
                .send()
                .await
                .map(|_| ())
                .map_err(aws_mutation("retire the managed route table"))
        }
        _ => Err(refuse(owner, "the managed route table changed or remains attached")),
    }
}

// --- [NEXT HOPS] -----------------------------------------------------------------------

pub(crate) async fn next_hop(accounts: &Accounts, region: &str, parent: &str, subnet: &str, prefix: IpNet, machine: VirtualMachine<'_>) -> Result<NextHop, VendorsError> {
    let client = Client::new(&accounts.aws(region, machine.reference).await?);
    let interface = gateway(&client, parent, subnet, machine).await?;
    (interface.source_dest_check() == Some(false)).ok_or_else(|| refuse(machine.reference, "the gateway interface is not configured to forward traffic"))?;
    let addresses = interface
        .private_ip_address()
        .into_iter()
        .chain(interface.private_ip_addresses().iter().filter_map(|value| value.private_ip_address()))
        .chain(interface.ipv6_address())
        .chain(interface.ipv6_addresses().iter().filter_map(|value| value.ipv6_address()));
    let addresses = addresses.map(str::parse).collect::<Result<Vec<core::net::IpAddr>, _>>().map_err(sdk(Provider::Aws, "decode gateway interface addresses"))?;
    addresses.iter().any(|address| prefix.contains(address)).ok_or_else(|| refuse(machine.reference, "the gateway has no address in this subnet"))?;
    Ok(NextHop::Interface(interface.network_interface_id().ok_or_else(|| missing(machine.reference))?.to_owned()))
}

pub(crate) async fn source_destination_check(
    accounts: &Accounts,
    region: &str,
    parent: &str,
    subnet: &str,
    machine: VirtualMachine<'_>,
    change: Option<(&SourceDestinationCheck, bool)>,
) -> Result<SourceDestinationCheck, VendorsError> {
    let client = Client::new(&accounts.aws(region, machine.reference).await?);
    let current = gateway(&client, parent, subnet, machine).await?;
    let read = |interface: &NetworkInterface| {
        let (id, enabled) = interface.network_interface_id().zip(interface.source_dest_check()).ok_or_else(|| missing(machine.reference))?;
        Ok::<_, VendorsError>(SourceDestinationCheck { interface: id.to_owned(), enabled })
    };
    let before = read(&current)?;
    let Some((expected, enabled)) = change else { return Ok(before) };
    (&before == expected).ok_or_else(|| refuse(machine.reference, "the interface or forwarding state changed before it was reconciled"))?;
    if before.enabled == enabled {
        return Ok(before);
    }
    if enabled {
        let visible = client
            .describe_route_tables()
            .filters(filter("vpc-id", parent))
            .into_paginator()
            .items()
            .send()
            .try_collect()
            .await
            .map_err(aws_error("inspect remaining routes to the gateway"))?;
        visible
            .iter()
            .flat_map(aws_sdk_ec2::types::RouteTable::routes)
            .all(|route| route.network_interface_id() != Some(before.interface.as_str()) && route.instance_id() != Some(machine.reference))
            .ok_or_else(|| refuse(machine.reference, "a native route still uses the forwarding interface"))?;
    }
    client
        .modify_network_interface_attribute()
        .network_interface_id(&before.interface)
        .source_dest_check(AttributeBooleanValue::builder().value(enabled).build())
        .send()
        .await
        .map_err(aws_mutation("set the owned gateway interface source-destination check"))?;
    read(&gateway(&client, parent, subnet, machine).await?).map_err(VendorsError::unconfirmed)
}

async fn gateway(client: &Client, parent: &str, subnet: &str, machine: VirtualMachine<'_>) -> Result<NetworkInterface, VendorsError> {
    (machine.identity == machine.reference).ok_or_else(|| refuse(machine.reference, "the instance ID differs from its recorded identity"))?;
    let mut observed = client
        .describe_network_interfaces()
        .set_filters(Some(vec![filter("attachment.instance-id", machine.reference), filter("vpc-id", parent), filter("subnet-id", subnet)]))
        .into_paginator()
        .items()
        .send();
    let single = || refuse(machine.reference, "the gateway must have exactly one interface in the selected subnet");
    let interface = observed.try_next().await.map_err(aws_error("read gateway network interfaces"))?.ok_or_else(single)?;
    observed.try_next().await.map_err(aws_error("read gateway network interfaces"))?.is_none().ok_or_else(single)?;
    Ok(interface)
}

// --- [ROUTES] --------------------------------------------------------------------------

pub(crate) async fn reconcile(
    accounts: &Accounts,
    region: &str,
    owner: &str,
    table: &TableIdentity,
    destination: IpNet,
    next_hop: Option<&NextHop>,
    previous: Option<&CloudRoute>,
) -> Result<Option<CloudRoute>, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let observed = route_lookup(&client, owner, table, destination).await?;
    (observed.as_ref() == previous).ok_or_else(|| refuse(owner, "the route changed before the request"))?;
    let (v4, v6) = match destination {
        IpNet::V4(prefix) => (Some(prefix.to_string()), None),
        IpNet::V6(prefix) => (None, Some(prefix.to_string())),
    };
    let (interface, peering) = match next_hop {
        Some(NextHop::Interface(interface)) => (Some(interface.clone()), None),
        Some(NextHop::Peering(peering)) => (None, Some(peering.clone())),
        None => (None, None),
        Some(NextHop::Address(_)) => return Err(refuse(owner, "EC2 routes require an interface or peering ID")),
    };
    match (previous, next_hop) {
        (Some(route), _) if !route.managed => return Err(refuse(owner, "the route belongs to another owner or the VPC's connected prefix")),
        (Some(route), Some(_)) if route.ready && route.next_hop.as_ref() == next_hop => return Ok(observed),
        (Some(_), Some(_)) => {
            client
                .replace_route()
                .route_table_id(&table.id)
                .set_network_interface_id(interface)
                .set_vpc_peering_connection_id(peering)
                .set_destination_cidr_block(v4)
                .set_destination_ipv6_cidr_block(v6)
                .send()
                .await
                .map_err(aws_mutation("replace the subnet route"))?;
        }
        (None, Some(_)) => {
            client
                .create_route()
                .route_table_id(&table.id)
                .set_network_interface_id(interface)
                .set_vpc_peering_connection_id(peering)
                .set_destination_cidr_block(v4)
                .set_destination_ipv6_cidr_block(v6)
                .customize()
                .config_override(once())
                .send()
                .await
                .map_err(aws_mutation("create the subnet route"))?;
        }
        (Some(_), None) => {
            client
                .delete_route()
                .route_table_id(&table.id)
                .set_destination_cidr_block(v4)
                .set_destination_ipv6_cidr_block(v6)
                .customize()
                .config_override(once())
                .send()
                .await
                .map_err(aws_mutation("delete the subnet route"))?;
        }
        (None, None) => return Ok(None),
    }
    route_lookup(&client, owner, table, destination).await.map_err(VendorsError::unconfirmed)
}

async fn route_lookup(client: &Client, owner: &str, identity: &TableIdentity, to: IpNet) -> Result<Option<CloudRoute>, VendorsError> {
    let observed = client.describe_route_tables().route_table_ids(&identity.id).send().await.map_err(aws_error("read the route"))?;
    let table = observed.route_tables().iter().filter(|table| owns(table, owner)).exactly_one().map_err(|_| refuse(owner, "the route table identity or owner no longer matches"))?;
    let routes = table.routes().iter().filter_map(|route| route_row(&identity.id, route, true).transpose()).collect::<Result<Vec<_>, _>>()?;
    routes.into_iter().filter(|route| route.destination == to).at_most_one().map_err(|_| VendorsError::Ambiguous { provider: Provider::Aws, resource: format!("{}/{to}", identity.id) })
}

fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }

fn refuse(resource: &str, reason: &'static str) -> VendorsError { VendorsError::Configuration { provider: Provider::Aws, resource: resource.to_owned(), reason } }
