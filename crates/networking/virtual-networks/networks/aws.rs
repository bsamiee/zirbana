use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, VpcCidrBlockStateCode, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode as Code, VpcState};
use futures::{Stream, StreamExt, TryStreamExt};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, write_error};
use zirbana_accounts::ec2::{Kind, filter, observation, owner_tags};
use zirbana_accounts::{Discovery, Location, Observation, Owner, Provider, ProviderError, Refusal};

use super::Networks;
use crate::resources::{Connection, Network, Peering, Segment, State, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Account {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let refused = |refusal: Refusal| Err(PROVIDER.refuse(spec.prefixes.iter().format(", "), refusal));
        match () {
            () if spec.prefixes.is_empty() || ranges(spec).count() < spec.prefixes.len() => refused(Refusal::Unsupported("a VPC needs IPv4 ranges alone")),
            () if spec.subnets.values().any(|subnet| subnet.source == Source::Create && subnet.location.is_none()) => refused(Refusal::Invalid("a subnet needs an Availability Zone")),
            () => Ok(()),
        }
    }

    fn routes_peerings(&self) -> bool { true }
}

// --- [LISTINGS]

macro_rules! listings {
    ($($name:ident($describe:ident) -> $native:ident, $operation:literal;)+) => {$(
        fn $name(client: &Client, filters: Option<Vec<Filter>>) -> impl Stream<Item = Result<types::$native, ProviderError>> + Send + use<> {
            items(client.$describe().set_filters(filters).into_paginator().items().send(), $operation)
        }
    )+};
}

listings! {
    vpcs(describe_vpcs) -> Vpc, "describe VPCs";
    subnets(describe_subnets) -> Subnet, "describe subnets";
    route_tables(describe_route_tables) -> RouteTable, "describe route tables";
    security_groups(describe_security_groups) -> SecurityGroup, "describe security groups";
    internet_gateways(describe_internet_gateways) -> InternetGateway, "describe internet gateways";
    vpc_peerings(describe_vpc_peering_connections) -> VpcPeeringConnection, "describe VPC peerings";
    interfaces(describe_network_interfaces) -> NetworkInterface, "describe network interfaces";
}

// --- [NETWORKS]

#[async_trait]
impl Kind for Network {
    const FILTER: &'static str = "vpc-id";

    fn list(_: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> {
        let region = client.config().region().map(ToString::to_string);
        vpcs(&client, filters).map(move |native| vpc(&native?, region.clone())).boxed()
    }

    async fn create(_: &Account, client: &Client, spec: &NetworkSpec, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let range = ranges(spec).next().ok_or_else(|| PROVIDER.refuse(owner, "a VPC needs an IPv4 range"))?;
        let creation = client.create_vpc().cidr_block(range.to_string()).tag_specifications(owner_tags(ResourceType::Vpc, owner));
        creation.send().await.map(|created| created.vpc.and_then(|vpc| vpc.vpc_id)).map_err(write_error("create the VPC"))
    }

    async fn apply(_: &Account, client: &Client, found: &Observation<Self>, spec: &&NetworkSpec) -> Result<(), ProviderError> {
        for range in ranges(spec).filter(|range| !found.observed.prefixes.contains(&IpNet::V4(*range))) {
            let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).cidr_block(range.to_string());
            addition.send().await.map_err(write_error("add an address range to the VPC"))?;
        }
        Ok(())
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        client.delete_vpc().vpc_id(&found.identity.id).send().await.map(drop).map_err(write_error("delete the VPC"))
    }
}

#[async_trait]
impl Kind for Subnet {
    const FILTER: &'static str = "subnet-id";

    fn list(_: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> { subnets(&client, filters).map(|native| subnet(&native?)).boxed() }

    async fn create(_: &Account, client: &Client, Segment { network, prefix, location }: Segment<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let zone = location.ok_or_else(|| PROVIDER.refuse(prefix, "a subnet needs an Availability Zone"))?;
        let creation = client.create_subnet().vpc_id(network).tag_specifications(owner_tags(ResourceType::Subnet, owner));
        let is_zone_id = zone.rsplit_once('-').is_some_and(|(_, last)| last.starts_with("az"));
        let creation = if is_zone_id { creation.availability_zone_id(zone) } else { creation.availability_zone(zone) };
        let creation = match prefix {
            IpNet::V4(range) => creation.cidr_block(range.to_string()),
            IpNet::V6(range) => creation.ipv6_cidr_block(range.to_string()).ipv6_native(true),
        };
        creation.send().await.map(|created| created.subnet.and_then(|subnet| subnet.subnet_id)).map_err(write_error("create the subnet"))
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        client.delete_subnet().subnet_id(&found.identity.id).send().await.map(drop).map_err(write_error("delete the subnet"))
    }
}

// --- [PEERINGS]

#[async_trait]
impl Kind for Peering {
    const FILTER: &'static str = "vpc-peering-connection-id";

    fn list(_: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> {
        vpc_peerings(&client, filters).try_filter(|native| ready(is_live(native))).map(|native| peering(&native?, false)).boxed()
    }

    async fn recover(account: &Account, &Connection { network, remote, accepts, .. }: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let (requester, accepter) = if accepts { (remote, network) } else { (network, remote) };
        let ends = vec![filter("requester-vpc-info.vpc-id", requester), filter("accepter-vpc-info.vpc-id", accepter)];
        let found = vpc_peerings(&Client::new(account.config()), Some(ends)).try_filter(|native| ready(is_live(native))).try_collect::<Vec<_>>().await?;
        let found = PROVIDER.unique(owner, found)?.map(|native| peering(&native, accepts)).transpose()?;
        Ok(found.map(|found| Observation { owner: found.owner.clone().or_else(|| accepts.then_some(Owner::Request(owner))), ..found }))
    }

    async fn create(_: &Account, client: &Client, Connection { network, remote, peer, accepts }: Connection<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        (!accepts).ok_or_else(|| PROVIDER.refuse(network, Refusal::State("the other network has not requested the peering yet")))?;
        let region = peer.region.as_deref().ok_or_else(|| PROVIDER.refuse(remote, "a peering needs the region of both networks"))?;
        let creation = client.create_vpc_peering_connection().vpc_id(network).peer_vpc_id(remote).peer_region(region).set_peer_owner_id(peer.account.clone());
        let created = creation.tag_specifications(owner_tags(ResourceType::VpcPeeringConnection, owner)).send().await.map_err(write_error("request the VPC peering"))?;
        Ok(created.vpc_peering_connection.and_then(|native| native.vpc_peering_connection_id))
    }

    async fn apply(_: &Account, client: &Client, found: &Observation<Self>, _: &Connection<'_>) -> Result<(), ProviderError> {
        client.accept_vpc_peering_connection().vpc_peering_connection_id(&found.identity.id).send().await.map(drop).map_err(write_error("accept the VPC peering"))
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        client.delete_vpc_peering_connection().vpc_peering_connection_id(&found.identity.id).send().await.map(drop).map_err(write_error("delete the VPC peering"))
    }
}

fn peering(native: &VpcPeeringConnection, is_accepter: bool) -> Result<Observation<Peering>, ProviderError> {
    let ends = [native.requester_vpc_info(), native.accepter_vpc_info()].map(|end| end.and_then(|end| end.vpc_id()).unwrap_or_default().to_owned());
    let [network, remote] = ends;
    let (network, remote) = if is_accepter { (remote, network) } else { (network, remote) };
    let state = match code(native) {
        Some(Code::Active) => State::Active,
        Some(Code::PendingAcceptance | Code::Provisioning | Code::InitiatingRequest) => State::Pending,
        Some(Code::Deleting) => State::Deleting,
        code => State::Other(code.map_or_default(|code| code.as_str().to_owned())),
    };
    observation(native.vpc_peering_connection_id(), native.tags(), state == State::Active, Peering { network, remote, state })
}

fn is_live(native: &VpcPeeringConnection) -> bool { !matches!(code(native), Some(Code::Deleted | Code::Rejected | Code::Expired | Code::Failed)) }

fn code(native: &VpcPeeringConnection) -> Option<&Code> { native.status().and_then(|status| status.code()) }

// --- [OBSERVATIONS]

fn vpc(native: &types::Vpc, region: Option<String>) -> Result<Observation<Network>, ProviderError> {
    let ipv4 = native.cidr_block_association_set().iter().filter(|range| range.cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
    let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
    let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv4.filter_map(|range| range.cidr_block())).chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
    observation(native.vpc_id(), native.tags(), native.state() == Some(&VpcState::Available), Network { prefixes, account: native.owner_id().map(str::to_owned), region })
}

fn subnet(native: &types::Subnet) -> Result<Observation<Subnet>, ProviderError> {
    let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&SubnetCidrBlockStateCode::Associated));
    let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
    let network = native.vpc_id().ok_or_else(|| missing(native.subnet_id().unwrap_or("a subnet")))?.to_owned();
    let subnet = Subnet { network, prefixes, location: native.availability_zone_id().map(str::to_owned), default: false };
    let location = Location { region: None, zone: native.availability_zone().map(str::to_owned) };
    Ok(Observation { location, ..observation(native.subnet_id(), native.tags(), native.state() == Some(&SubnetState::Available), subnet)? })
}

fn ranges(spec: &NetworkSpec) -> impl Iterator<Item = Ipv4Net> {
    spec.prefixes.iter().filter_map(|prefix| match prefix {
        IpNet::V4(prefix) => Some(*prefix),
        IpNet::V6(_) => None,
    })
}

fn prefixes<'range>(ranges: impl Iterator<Item = &'range str>) -> Result<BTreeSet<IpNet>, ProviderError> {
    ranges.map(str::parse).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
