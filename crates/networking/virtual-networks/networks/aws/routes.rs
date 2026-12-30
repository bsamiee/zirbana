use core::{convert::identity, future::ready};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, AttributeBooleanValue, NetworkInterface, ResourceType, RouteOrigin, RouteState, RouteTableAssociation, RouteTableAssociationStateCode};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream::BoxStream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{self, Native, Regional, filter, made, owner_tags, tag};
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Lookup, MutationBatch, Natives, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Scope, Submission, present};

use super::{PROVIDER, missing};
use crate::resources::{DesiredRoute, IpForwarding, IpForwardingRequest, NextHop, Route, RouteChange, RouteTable, RouteTableRequest};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTE_TABLES]

#[async_trait]
impl Kind<Account> for RouteTable {
    type Native = Regional<types::RouteTable>;

    const ENDPOINT: &'static str = "route-table-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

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
        let is_kept = added.all(|route| destination(route).is_some_and(|at| wanted.routes.contains_key(&at)));
        is_kept.ok_or_else(|| PROVIDER.refuse(wanted.subnet, Refusal::State("a route table of its own would take routes of the main table from it")))?;
        let creation = account.writer(account.location()).create_route_table().vpc_id(wanted.network).tag_specifications(owner_tags(ResourceType::RouteTable, owner));
        made(creation.send().await.map_err(write_error("create the subnet's route table"))?.route_table.and_then(|table| table.route_table_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, request: &RouteTableRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (found.identity.id.as_str(), &account.writer(&found.location));
        let tables = tables(account, request.network).await?;
        let native = tables.iter().find(|table| table.route_table_id() == Some(id)).ok_or_else(|| missing(id))?;
        let current = Self::observe(account, native.clone()).await?.observed;
        let is_private = |(at, desired): (&IpNet, &DesiredRoute)| at.prefix_len() == 0 && matches!(desired, DesiredRoute::Through(hop) if !matches!(hop, NextHop::InternetGateway(_)));
        let main = tables.iter().filter(|table| is_main(table) && !request.routes.iter().any(is_private)).flat_map(|table| table.routes());
        let carried = main.filter(|route| is_exit(route)).filter_map(|route| Some((destination(route)?, DesiredRoute::Through(next_hop(route)?))));
        let request = RouteTableRequest { routes: carried.chain(request.routes.clone()).collect(), members: Vec::new(), ..*request };
        let (withdrawn, led): (Vec<_>, Vec<_>) = current.changes(&request).partition(|change| matches!(change, RouteChange::Delete(_)));
        let sent = MutationBatch::default().then(led.into_iter().map(|change| write(client, id, change))).await?;
        let association = async { client.associate_route_table().route_table_id(id).subnet_id(request.subnet).send().await.map(|_| None).map_err(write_error("associate the subnet's route table")) };
        let sent = sent.then((!is_associated(native, request.subnet)).then_some(association)).await?;
        sent.then(withdrawn.into_iter().map(|change| write(client, id, change))).await.map(|sent| sent.operation)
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

async fn write(client: &Client, table: &str, change: RouteChange<'_>) -> Result<Option<Operation>, ProviderError> {
    let (RouteChange::Create { destination, .. } | RouteChange::Replace { route: &Route { destination, .. }, .. } | RouteChange::Delete(&Route { destination, .. })) = change;
    let block = Some(destination.to_string());
    let (ipv4, ipv6) = if destination.addr().is_ipv4() { (block, None) } else { (None, block) };
    macro_rules! sent {
        ($call:ident, $operation:literal $(, $hop:ident)?) => {{
            let request = client.$call().route_table_id(table).set_destination_cidr_block(ipv4).set_destination_ipv6_cidr_block(ipv6);
            $(let request = request.set_network_interface_id($hop.try_as_interface_ref().cloned()).set_vpc_peering_connection_id($hop.try_as_peering_ref().cloned());
            let request = request.set_gateway_id($hop.try_as_internet_gateway_ref().cloned()).set_nat_gateway_id($hop.try_as_nat_gateway_ref().cloned());)?
            request.send().await.map(|_| None).map_err(write_error($operation))
        }};
    }
    match change {
        RouteChange::Create { next_hop, .. } => sent!(create_route, "create the route", next_hop),
        RouteChange::Replace { next_hop, .. } => sent!(replace_route, "replace the route", next_hop),
        RouteChange::Delete(_) => present(sent!(delete_route, "delete the route")).map(Option::flatten),
    }
}

// --- [IP_FORWARDING]

#[async_trait]
impl Kind<Account> for IpForwarding {
    type Native = Regional<NetworkInterface>;

    const ENDPOINT: &'static str = "network-interface-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Regional<NetworkInterface>, ProviderError>> {
        let interfaces = Natives::<Regional<NetworkInterface>>::rows(account, <Self as Kind<Account>>::ENDPOINT, lookup);
        interfaces.try_filter(|native| ready(native.source_dest_check() == Some(false) || marks(native).next().is_some())).boxed()
    }

    async fn observe(_: &Account, native: Regional<NetworkInterface>) -> Result<Observation<Self>, ProviderError> {
        let id = native.network_interface_id().unwrap_or("a network interface");
        let (network, is_checked) = native.vpc_id().zip(native.source_dest_check()).ok_or_else(|| missing(id))?;
        let owner = marks(&native).find_map(Owner::parse);
        let forwarding = Self { network: network.to_owned(), enabled: !is_checked, marked: owner.is_some(), next_hops: BTreeSet::from([NextHop::Interface(id.to_owned())]) };
        Ok(Observation { owner, ..native.observation(true, forwarding)? })
    }

    async fn find_order(account: &Account, wanted: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let id = wanted.machine.identity.id.as_str();
        let place = vec![filter("attachment.instance-id", id), filter("subnet-id", wanted.subnet)];
        let interfaces = NetworkInterface::list(&Client::new(account.config()), Some(place)).try_collect::<Vec<_>>().await?;
        let Some(native) = PROVIDER.unique(id, interfaces)? else { return Ok(None) };
        Self::observe(account, Regional { region: account.region()?.to_owned(), native }).await.map(Some)
    }

    async fn apply(account: &Account, found: &Observation<Self>, wanted: &IpForwardingRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = wanted.machine.owner.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Foreign))?;
        let marking = account.writer(&found.location).create_tags().resources(&found.identity.id).tags(tag(Self::MARK, owner));
        let marking = async { marking.send().await.map(|_| None).map_err(write_error("mark the interface that forwards")) };
        let marked = MutationBatch::default().then([marking]).await?;
        marked.then([forward(account, found, true)]).await.map(|sent| sent.operation)
    }

    async fn check_removal(account: &Account, found: &Observation<Self>) -> Result<(), ProviderError> {
        let id = found.identity.id.as_str();
        let tables = tables(account, &found.observed.network).await?;
        let is_used = tables.iter().flat_map(|table| table.routes()).any(|route| route.network_interface_id() == Some(id));
        (!is_used).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a route still leads to the interface")))
    }

    async fn delete(account: &Account, found: &Observation<Self>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let closed = MutationBatch::default().then([forward(account, found, false)]).await?;
        let unmarking = account.writer(&found.location).delete_tags().resources(&found.identity.id).tags(types::Tag::builder().key(Self::MARK).build());
        let unmarking = async { unmarking.send().await.map(|_| None).map_err(write_error("take the mark off the interface that forwarded")) };
        closed.then([unmarking]).await.map(|sent| sent.operation)
    }
}

fn marks(native: &NetworkInterface) -> impl Iterator<Item = &str> { native.tag_set().iter().filter(|tag| tag.key() == Some(IpForwarding::MARK)).filter_map(types::Tag::value) }

async fn forward(account: &Account, found: &Observation<IpForwarding>, enabled: bool) -> Result<Option<Operation>, ProviderError> {
    let checked = AttributeBooleanValue::builder().value(!enabled).build();
    let request = account.writer(&found.location).modify_network_interface_attribute().network_interface_id(&found.identity.id).source_dest_check(checked);
    request.send().await.map(|_| None).map_err(write_error("set the interface's source and destination check"))
}
