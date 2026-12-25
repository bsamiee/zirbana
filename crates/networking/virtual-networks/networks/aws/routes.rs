use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, AttributeBooleanValue, NetworkInterface, ResourceType, RouteOrigin, RouteState, RouteTableAssociation, RouteTableAssociationStateCode as AssociationCode};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native, Regional, filter, made, owner_tags};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission, present};

use super::{PROVIDER, missing};
use crate::networks::each;
use crate::resources::{Forwarder, INTERNET, IpForwarding, NextHop, Route, RouteTable, Routing};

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
        let is_stated = |route: &types::Route| route.origin() == Some(&RouteOrigin::CreateRoute) && !is_internet(route);
        let read = |route: &types::Route| {
            let destination = destination(route)?;
            let ready = route.state() == Some(&RouteState::Active);
            Some(Route { destination, id: format!("{id}/{destination}"), next_hop: next_hop(route), owned: is_marked && is_stated(route), ready })
        };
        let (stated, inherited): (Vec<_>, Vec<_>) = native.routes().iter().partition(|route| is_stated(route));
        let failed = native.associations().iter().filter_map(RouteTableAssociation::association_state).find(|held| held.state() == Some(&AssociationCode::Failed));
        let is_changing = native.associations().iter().any(|held| matches!(association(held), Some(AssociationCode::Associating | AssociationCode::Disassociating)));
        let table = Self {
            network: network.to_owned(),
            subnets: associations(&native).map(|(subnet, _)| subnet.to_owned()).collect(),
            routes: stated.into_iter().filter_map(read).collect(),
            inherited: inherited.into_iter().filter_map(read).collect(),
        };
        let failure = failed.map(|held| held.status_message().unwrap_or(AssociationCode::Failed.as_str()).to_owned());
        Ok(Observation { failure, ..native.observation(!is_changing, table)? })
    }

    async fn recover(account: &Account, wanted: &Routing<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let tables = tables(account, wanted.network).await?;
        let marked = PROVIDER.unique(owner, tables.iter().filter(|table| ec2::owner(table.tags()) == Some(Owner::Request(owner))))?;
        match marked.or_else(|| tables.iter().find(|table| is_associated(table, wanted.subnet))) {
            Some(native) => Self::observe(account, native.clone()).await.map(Some),
            None => Ok(None),
        }
    }

    async fn create(account: &Account, wanted: Routing<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let tables = tables(account, wanted.network).await?;
        let main = tables.iter().find(|table| is_main(table)).ok_or_else(|| missing(wanted.network))?;
        let is_stated = |route: &types::Route| destination(route).is_some_and(|destination| matches!(wanted.routes.get(&destination), Some(Some(_))));
        let is_kept = main.routes().iter().all(|route| route.origin() == Some(&RouteOrigin::CreateRouteTable) || is_internet(route) || is_stated(route));
        is_kept.ok_or_else(|| PROVIDER.refuse(wanted.subnet, Refusal::State("a route table of its own would take routes of the main table from it")))?;
        let creation = account.writer(account.location()).create_route_table().vpc_id(wanted.network).tag_specifications(owner_tags(ResourceType::RouteTable, owner));
        made(creation.send().await.map_err(write_error("create the subnet's route table"))?.route_table.and_then(|table| table.route_table_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, wanted: &Routing<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (found.identity.id.as_str(), &account.writer(&found.location));
        let tables = tables(account, wanted.network).await?;
        let native = tables.iter().find(|table| table.route_table_id() == Some(id)).ok_or_else(|| missing(id))?;
        let is_private = matches!(wanted.routes.get(&INTERNET[0]), Some(Some(_)));
        let held = native.routes().iter().filter(|route| route.origin() == Some(&RouteOrigin::CreateRoute) && (is_private || !is_internet(route)));
        let main = tables.iter().filter(|table| !is_private && is_main(table)).flat_map(|table| table.routes());
        let carried = main.filter(|route| is_internet(route) && route.state() == Some(&RouteState::Active)).filter_map(|route| Some((destination(route)?, next_hop(route))));
        let stated = wanted.routes.iter().filter(|(_, hop)| hop.is_some()).map(|(destination, hop)| (*destination, hop.clone()));
        let routes = held.filter_map(destination).map(|destination| (destination, None)).chain(carried).chain(stated).collect::<BTreeMap<_, _>>();
        let led = routes.iter().filter_map(|(destination, hop)| Some((*destination, hop.as_ref()?, route_at(native, *destination))));
        let led = led.filter(|(_, hop, current)| current.and_then(next_hop).as_ref() != Some(*hop)).map(|(destination, hop, current)| write(client, id, destination, hop, current.is_some()));
        let is_begun = each(false, led).await?;
        let association = async { client.associate_route_table().route_table_id(id).subnet_id(wanted.subnet).send().await.map(drop).map_err(write_error("associate the subnet's route table")) };
        let is_begun = each(is_begun, (!is_associated(native, wanted.subnet)).then_some(association)).await?;
        let withdrawn = routes.iter().filter(|(_, hop)| hop.is_none()).map(|(destination, _)| withdraw(client, id, *destination));
        each(is_begun, withdrawn).await.map(|_| None)
    }

    async fn delete(account: &Account, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let native = Natives::<Regional<types::RouteTable>>::fetch(account, <Self as Kind<Account>>::ENDPOINT, &found.identity.id).await?;
        let held = native.iter().flat_map(|native| associations(native)).filter_map(|(_, held)| held.route_table_association_id()).collect_vec();
        match (held.as_slice(), found.ready) {
            ([], true) => present(Natives::<Regional<types::RouteTable>>::erase(account, <Self as Kind<Account>>::ENDPOINT, found, request).await).map(Option::flatten),
            ([], false) => Ok(None),
            (held, _) => {
                let client = &account.writer(&found.location);
                let detached =
                    held.iter().map(async |association| present(client.disassociate_route_table().association_id(*association).send().await.map_err(write_error("detach the route table"))).map(drop));
                each(false, detached).await.map(|_| None)
            }
        }
    }
}

async fn tables(account: &Account, network: &str) -> Result<Vec<Regional<types::RouteTable>>, ProviderError> {
    Natives::<Regional<types::RouteTable>>::rows(account, "vpc-id", Some(Lookup::Id(network))).try_collect().await
}

fn association(held: &RouteTableAssociation) -> Option<&AssociationCode> { held.association_state()?.state() }

fn associations(table: &types::RouteTable) -> impl Iterator<Item = (&str, &RouteTableAssociation)> {
    let is_live = |held: &&RouteTableAssociation| !matches!(association(held), Some(AssociationCode::Disassociating | AssociationCode::Disassociated | AssociationCode::Failed));
    table.associations().iter().filter(is_live).filter_map(|held| Some((held.subnet_id()?, held)))
}

pub(super) fn is_associated(table: &types::RouteTable, subnet: &str) -> bool { associations(table).any(|(held, _)| held == subnet) }

pub(super) fn is_main(table: &types::RouteTable) -> bool { table.associations().iter().any(|association| association.main() == Some(true)) }

// --- [ROUTES]

pub(super) fn route_at(table: &types::RouteTable, at: IpNet) -> Option<&types::Route> { table.routes().iter().find(|route| destination(route) == Some(at)) }

pub(super) fn destination(route: &types::Route) -> Option<IpNet> { route.destination_cidr_block().or(route.destination_ipv6_cidr_block())?.parse().ok() }

pub(super) fn is_internet(route: &types::Route) -> bool { matches!(next_hop(route), Some(NextHop::InternetGateway(_))) }

fn next_hop(route: &types::Route) -> Option<NextHop> {
    let gateway = || route.gateway_id().filter(|id| id.starts_with("igw-")).map(|id| NextHop::InternetGateway(id.to_owned()));
    let peering = route.vpc_peering_connection_id().map(|id| NextHop::Peering(id.to_owned()));
    let interface = || route.network_interface_id().map(|id| NextHop::Interface(id.to_owned()));
    let nat = || route.nat_gateway_id().map(|id| NextHop::NatGateway(id.to_owned()));
    peering.or_else(interface).or_else(nat).or_else(gateway)
}

pub(super) async fn write(client: &Client, table: &str, destination: IpNet, hop: &NextHop, is_held: bool) -> Result<(), ProviderError> {
    let (ipv4, ipv6) = blocks(destination);
    let (interface, peering, gateway) = (hop.try_as_interface_ref().cloned(), hop.try_as_peering_ref().cloned(), hop.try_as_internet_gateway_ref().cloned());
    if is_held {
        let request = client.replace_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
        let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway);
        request.send().await.map(drop).map_err(write_error("replace the route"))
    } else {
        let request = client.create_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
        let request = request.set_network_interface_id(interface).set_vpc_peering_connection_id(peering).set_gateway_id(gateway);
        request.send().await.map(drop).map_err(write_error("create the route"))
    }
}

pub(super) async fn withdraw(client: &Client, table: &str, destination: IpNet) -> Result<(), ProviderError> {
    let (ipv4, ipv6) = blocks(destination);
    let deletion = client.delete_route().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
    present(deletion.send().await.map_err(write_error("delete the route"))).map(drop)
}

fn blocks(destination: IpNet) -> (Option<String>, Option<String>) {
    match destination {
        IpNet::V4(prefix) => (Some(prefix.to_string()), None),
        IpNet::V6(prefix) => (None, Some(prefix.to_string())),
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
        Ok(Observation { owner: None, ..native.observation(true, forwarding)? })
    }

    async fn recover(account: &Account, wanted: &Forwarder<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let id = wanted.machine.identity.id.as_str();
        let place = vec![filter("attachment.instance-id", id), filter("subnet-id", wanted.subnet)];
        let interfaces = NetworkInterface::list(&Client::new(account.config()), Some(place)).try_collect::<Vec<_>>().await?;
        let Some(native) = PROVIDER.unique(id, interfaces)? else { return Ok(None) };
        let found = Self::observe(account, Regional { region: account.region()?.to_owned(), native }).await?;
        Ok(Some(Observation { owner: Some(Owner::Request(owner)), ..found }))
    }

    async fn apply(account: &Account, found: &Observation<Self>, _: &Forwarder<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { forward(account, found, true).await }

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
