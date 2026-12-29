use core::{convert::identity, future::ready};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, AttributeBooleanValue, NetworkInterface, ResourceType, RouteOrigin, RouteState, RouteTableAssociation, RouteTableAssociationStateCode};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream::BoxStream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native, Regional, filter, made, owner_tags};
use zirbana_accounts::{Kind, Lookup, MutationBatch, Natives, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission, present};

use super::{PROVIDER, missing};
use crate::resources::{IpForwarding, IpForwardingRequest, NextHop, Route, RouteTable, RouteTableRequest};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Kind<Account> for RouteTable {
    type Native = Regional<types::RouteTable>;

    const ENDPOINT: &'static str = "route-table-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<types::RouteTable>) -> Result<Observation<Self>, ProviderError> {
        let (id, network) = native.route_table_id().zip(native.vpc_id()).ok_or_else(|| missing("a route table"))?;
        let is_marked = ec2::owner(native.tags()).is_some();
        let read = |route: &types::Route| {
            let destination = destination(route)?;
            let created = route.origin() == Some(&RouteOrigin::CreateRoute);
            let is_stated = created && !is_internet(route);
            let ready = route.state() == Some(&RouteState::Active);
            let route = Route { destination, id: format!("{id}/{destination}"), next_hop: next_hop(route), owned: is_marked && created, ready };
            Some(if is_stated { Either::Left(route) } else { Either::Right(route) })
        };
        let (routes, inherited) = native.routes().iter().filter_map(read).partition_map(identity);
        let failed = native.associations().iter().filter_map(RouteTableAssociation::association_state).find(|held| held.state() == Some(&RouteTableAssociationStateCode::Failed));
        let is_changing = native.associations().iter().any(|held| matches!(association(held), Some(RouteTableAssociationStateCode::Associating | RouteTableAssociationStateCode::Disassociating)));
        let table = Self { network: network.to_owned(), subnets: associations(&native).map(|(subnet, _)| subnet.to_owned()).collect(), routes, inherited };
        let failure = failed.map(|held| held.status_message().unwrap_or(RouteTableAssociationStateCode::Failed.as_str()).to_owned());
        Ok(Observation { failure, ..native.observation(!is_changing, table)? })
    }

    async fn find_order(account: &Account, wanted: &RouteTableRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let tables = tables(account, wanted.network).await?;
        let marked = PROVIDER.unique(owner, tables.iter().filter(|table| ec2::owner(table.tags()) == Some(Owner::Request(owner))))?;
        let joined = tables.iter().find(|table| is_associated(table, wanted.subnet));
        if let Some(other) = joined.filter(|table| ec2::owner(table.tags()) != Some(Owner::Request(owner))) {
            let id = other.route_table_id().ok_or_else(|| missing(wanted.subnet))?;
            let routes = other.routes().iter().filter_map(|route| Some(format!("{} via {:?}", destination(route)?, next_hop(route)))).join(", ");
            return Err(PROVIDER
                .refuse(format_args!("route table {id} of subnet {} ({routes})", wanted.subnet), Refusal::State("the subnet uses another table. Remove its association before ordering new routes")));
        }
        let found = marked.or(joined);
        if let Some(shared) = found.filter(|table| associations(table).any(|(subnet, _)| subnet != wanted.subnet) || is_main(table)) {
            return Err(PROVIDER.refuse(shared.route_table_id().unwrap_or(wanted.subnet), Refusal::State("the table also serves other subnets. Give this subnet a separate table")));
        }
        OptionFuture::from(found.map(|native| Self::observe(account, native.clone()))).await.transpose()
    }

    async fn create(account: &Account, wanted: RouteTableRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let tables = tables(account, wanted.network).await?;
        let mut added = tables.iter().filter(|table| is_main(table)).flat_map(|table| table.routes()).filter(|route| route.origin() != Some(&RouteOrigin::CreateRouteTable) && !is_internet(route));
        let is_kept = added.all(|route| destination(route).is_some_and(|at| wanted.routes.contains_key(&at) || wanted.deferred.contains(&at)));
        is_kept.ok_or_else(|| PROVIDER.refuse(wanted.subnet, Refusal::State("a route table of its own would take routes of the main table from it")))?;
        let creation = account.writer(account.location()).create_route_table().client_token(owner.to_string()).vpc_id(wanted.network).tag_specifications(owner_tags(ResourceType::RouteTable, owner));
        made(creation.send().await.map_err(write_error("create the subnet's route table"))?.route_table.and_then(|table| table.route_table_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, wanted: &RouteTableRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (found.identity.id.as_str(), &account.writer(&found.location));
        let tables = tables(account, wanted.network).await?;
        let native = tables.iter().find(|table| table.route_table_id() == Some(id)).ok_or_else(|| missing(id))?;
        let held = native.routes().iter().filter(|route| route.origin() == Some(&RouteOrigin::CreateRoute));
        let main = tables.iter().filter(|table| is_main(table)).flat_map(|table| table.routes());
        let private = wanted.routes.iter().any(|(at, via)| at.prefix_len() == 0 && via.as_ref().is_some_and(|hop| !matches!(hop, NextHop::InternetGateway(_))));
        let carried = main
            .filter(|route| !private && is_exit(route))
            .filter_map(|route| Some((destination(route)?, next_hop(route))))
            .filter(|(at, _)| !wanted.routes.contains_key(at) && !wanted.deferred.contains(at));
        let stated = wanted.routes.iter().filter(|(_, hop)| hop.is_some()).map(|(destination, hop)| (*destination, hop.clone()));
        let routes = held.filter_map(destination).filter(|at| !wanted.deferred.contains(at)).map(|destination| (destination, None)).chain(carried).chain(stated).collect::<BTreeMap<_, _>>();
        let led = routes.iter().filter(|(destination, hop)| hop.is_some() && route_at(native, **destination).filter(|route| route.state() == Some(&RouteState::Active)).and_then(next_hop) != **hop);
        let sent = MutationBatch::default().then(led.map(|(destination, hop)| write(client, native, *destination, hop.as_ref()))).await?;
        let association = async { client.associate_route_table().route_table_id(id).subnet_id(wanted.subnet).send().await.map(|_| None).map_err(write_error("associate the subnet's route table")) };
        let sent = sent.then((!is_associated(native, wanted.subnet)).then_some(association)).await?;
        let withdrawn = routes.iter().filter(|(_, hop)| hop.is_none()).map(|(destination, _)| write(client, native, *destination, None));
        sent.then(withdrawn).await.map(|sent| sent.operation)
    }

    async fn delete(account: &Account, found: &Observation<Self>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let native = Self::fetch(account, &found.identity.id).await?;
        let held = native.iter().flat_map(|native| associations(native)).filter_map(|(_, held)| held.route_table_association_id()).collect_vec();
        let client = account.writer(&found.location);
        if held.is_empty() && found.ready {
            return present(types::RouteTable::delete(client, found.identity.id.clone()).await).map(|_| None);
        }
        let detached =
            held.iter().map(async |association| present(client.disassociate_route_table().association_id(*association).send().await.map_err(write_error("detach the route table"))).map(|_| None));
        MutationBatch::default().then(detached).await.map(|sent| sent.operation)
    }
}

async fn tables(account: &Account, network: &str) -> Result<Vec<Regional<types::RouteTable>>, ProviderError> {
    Natives::<Regional<types::RouteTable>>::rows(account, "vpc-id", Some(Lookup::Id(network))).try_collect().await
}

fn association(held: &RouteTableAssociation) -> Option<&RouteTableAssociationStateCode> { held.association_state()?.state() }

fn associations(table: &types::RouteTable) -> impl Iterator<Item = (&str, &RouteTableAssociation)> {
    let is_live = |held: &&RouteTableAssociation| {
        !matches!(association(held), Some(RouteTableAssociationStateCode::Disassociating | RouteTableAssociationStateCode::Disassociated | RouteTableAssociationStateCode::Failed))
    };
    table.associations().iter().filter(is_live).filter_map(|held| Some((held.subnet_id()?, held)))
}

fn is_associated(table: &types::RouteTable, subnet: &str) -> bool { associations(table).any(|(held, _)| held == subnet) }

fn is_main(table: &types::RouteTable) -> bool { table.associations().iter().any(|association| association.main() == Some(true)) }

// --- [ROUTES]

fn route_at(table: &types::RouteTable, at: IpNet) -> Option<&types::Route> { table.routes().iter().find(|route| destination(route) == Some(at)) }

fn destination(route: &types::Route) -> Option<IpNet> { route.destination_cidr_block().or(route.destination_ipv6_cidr_block())?.parse().ok() }

fn is_internet(route: &types::Route) -> bool { matches!(next_hop(route), Some(NextHop::InternetGateway(_))) }

fn is_exit(route: &types::Route) -> bool { is_internet(route) && route.state() == Some(&RouteState::Active) }

fn next_hop(route: &types::Route) -> Option<NextHop> {
    let hops: [(Option<&str>, fn(String) -> NextHop); _] = [
        (route.vpc_peering_connection_id(), NextHop::Peering),
        (route.network_interface_id(), NextHop::Interface),
        (route.nat_gateway_id(), NextHop::NatGateway),
        (route.gateway_id().filter(|id| id.starts_with("igw-")), NextHop::InternetGateway),
    ];
    hops.into_iter().find_map(|(id, hop)| id.map(str::to_owned).map(hop))
}

async fn write(client: &Client, table: &types::RouteTable, destination: IpNet, hop: Option<&NextHop>) -> Result<Option<Operation>, ProviderError> {
    let block = Some(destination.to_string());
    let (ipv4, ipv6) = if destination.addr().is_ipv4() { (block, None) } else { (None, block) };
    macro_rules! sent {
        ($call:ident, $operation:literal $(, $hop:ident)?) => {{
            let request = client.$call().set_route_table_id(table.route_table_id.clone()).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
            $(let request = request.set_network_interface_id($hop.try_as_interface_ref().cloned()).set_vpc_peering_connection_id($hop.try_as_peering_ref().cloned());
            let request = request.set_gateway_id($hop.try_as_internet_gateway_ref().cloned()).set_nat_gateway_id($hop.try_as_nat_gateway_ref().cloned());)?
            request.send().await.map(|_| None).map_err(write_error($operation))
        }};
    }
    match (hop, route_at(table, destination)) {
        (None, _) => present(sent!(delete_route, "delete the route")).map(Option::flatten),
        (Some(hop), Some(_)) => sent!(replace_route, "replace the route", hop),
        (Some(hop), None) => sent!(create_route, "create the route", hop),
    }
}

// --- [IP_FORWARDING]

#[async_trait]
impl Kind<Account> for IpForwarding {
    type Native = Regional<NetworkInterface>;

    const ENDPOINT: &'static str = "network-interface-id";
    const MARKS: bool = false;

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Regional<NetworkInterface>, ProviderError>> {
        let interfaces = Natives::<Regional<NetworkInterface>>::rows(account, <Self as Kind<Account>>::ENDPOINT, lookup);
        interfaces.try_filter(|native| ready(native.source_dest_check() == Some(false))).boxed()
    }

    async fn observe(_: &Account, native: Regional<NetworkInterface>) -> Result<Observation<Self>, ProviderError> {
        let id = native.network_interface_id().unwrap_or("a network interface");
        let (network, is_checked) = native.vpc_id().zip(native.source_dest_check()).ok_or_else(|| missing(id))?;
        let forwarding = Self { network: network.to_owned(), enabled: !is_checked, next_hops: BTreeSet::from([NextHop::Interface(id.to_owned())]) };
        native.observation(true, forwarding)
    }

    async fn find_order(account: &Account, wanted: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let id = wanted.machine.identity.id.as_str();
        let place = vec![filter("attachment.instance-id", id), filter("subnet-id", wanted.subnet)];
        let interfaces = NetworkInterface::list(&Client::new(account.config()), Some(place)).try_collect::<Vec<_>>().await?;
        let Some(native) = PROVIDER.unique(id, interfaces)? else { return Ok(None) };
        Self::observe(account, Regional { region: account.region()?.to_owned(), native }).await.map(Some)
    }

    async fn apply(account: &Account, found: &Observation<Self>, _: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, found, true).await }

    async fn check_removal(account: &Account, found: &Observation<Self>) -> Result<(), ProviderError> {
        let id = found.identity.id.as_str();
        let tables = tables(account, &found.observed.network).await?;
        let is_used = tables.iter().flat_map(|table| table.routes()).any(|route| route.network_interface_id() == Some(id));
        (!is_used).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a route still leads to the interface")))
    }

    async fn delete(account: &Account, found: &Observation<Self>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, found, false).await }
}

async fn forward(account: &Account, found: &Observation<IpForwarding>, enabled: bool) -> Result<Option<Operation>, ProviderError> {
    let checked = AttributeBooleanValue::builder().value(!enabled).build();
    let request = account.writer(&found.location).modify_network_interface_attribute().network_interface_id(&found.identity.id).source_dest_check(checked);
    request.send().await.map(|_| None).map_err(write_error("set the interface's source and destination check"))
}
