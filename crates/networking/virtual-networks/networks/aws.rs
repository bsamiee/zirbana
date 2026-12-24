use core::error;
use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::types::{self, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, VpcCidrBlockStateCode, VpcState};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, write_error};
use zirbana_accounts::ec2::{Kind, observation, once, owner_tags};
use zirbana_accounts::{Discovery, Location, Observation, Provider, ProviderError, Refusal, Submission};

use super::{Capability, Desired, Networks, Request, UNSUPPORTED, erase, found, put, resources};
use crate::resources::{Network, Resource, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod peerings;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Account {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::HoldsTables | Capability::RoutesPeerings | Capability::SetsForwarding) }

    fn marks(&self, resource: &Resource) -> bool { !matches!(resource, Resource::Ingress(_) | Resource::IpForwarding(_)) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let refused = |refusal: Refusal| Err(PROVIDER.refuse(spec.prefixes.iter().format(", "), refusal));
        match () {
            () if spec.prefixes.is_empty() || ranges(spec).count() < spec.prefixes.len() => refused(Refusal::Unsupported("a VPC needs IPv4 ranges alone")),
            () if spec.subnets.values().any(|subnet| subnet.source == Source::Create && subnet.location.is_none()) => refused(Refusal::Invalid("a subnet needs an Availability Zone")),
            () => Ok(()),
        }
    }

    fn list(&self) -> Discovery<'_, Resource> {
        self.discover(|config| {
            let client = Client::new(&config);
            stream::select_all([
                resources(<Network as Kind>::list(self, client.clone(), None)),
                resources(<Subnet as Kind>::list(self, client.clone(), None)),
                security_groups(&client, None).map(|native| firewall::group(&native?, None)).boxed(),
                vpc_peerings(&client, None).try_filter(|native| ready(peerings::is_live(native))).map(|native| peerings::peering(&native?, None)).boxed(),
                route_tables(&client, None).map(|native| routes::table(&native?, None)).boxed(),
            ])
            .boxed()
        })
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let client = &Client::new(self.config());
        match &request.desired {
            Desired::Network(_) => found::<Network>(self, request.lookup()).await,
            Desired::Subnet(_) => found::<Subnet>(self, request.lookup()).await,
            Desired::Firewall { subnets } => firewall::read(client, request, subnets).await,
            Desired::Peering { remote, accepts, .. } => peerings::read(client, request, remote, *accepts).await,
            Desired::IpForwarding { subnet, machine } => routes::ip_forwarding(client, request.network_id(), subnet, machine).await.map(Some),
            Desired::RouteTable { subnet, .. } => routes::read(client, request, subnet).await,
            Desired::Ingress { .. } | Desired::NatGateway(_) => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, held: Option<&Observation<Resource>>, id: Uuid) -> Result<Submission, ProviderError> {
        let client = &Client::new(self.config());
        match &request.desired {
            Desired::Network(spec) => put::<Network>(self, (request.owner, id), held, spec, spec).await,
            Desired::Subnet(wanted) => put::<Subnet>(self, (request.owner, id), held, wanted, &wanted).await,
            Desired::Firewall { subnets } => firewall::put(client, request, subnets).await,
            Desired::Ingress { firewall, rule } => firewall::open(client, request.owner, firewall, *rule).await,
            Desired::Peering { remote, network, accepts } => peerings::put(client, request, (remote, network), *accepts, held).await,
            Desired::IpForwarding { .. } => routes::forward(client, held, true).await,
            Desired::RouteTable { subnet, routes, .. } => routes::put(client, request, subnet, routes, held, id).await,
            Desired::NatGateway(_) => Err(PROVIDER.refuse(request.lookup(), UNSUPPORTED)),
        }
    }

    async fn mark(&self, found: &Observation<Resource>, owner: Uuid, _: Uuid) -> Result<Submission, ProviderError> { self.tag(found, owner).await.map(|()| Submission::new(&found.identity.id, None)) }

    async fn delete(&self, found: &Observation<Resource>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let (client, id) = (&Client::new(self.config()), &found.identity.id);
        match &found.observed {
            Resource::Network(network) => erase(self, found, network, attempt).await.map(drop),
            Resource::Subnet(subnet) => erase(self, found, subnet, attempt).await.map(drop),
            Resource::Firewall(firewall) => firewall::delete(client, found, firewall).await,
            Resource::Ingress(rule) => firewall::close(client, id, [*rule]).await,
            Resource::Peering(_) => {
                let deletion = client.delete_vpc_peering_connection().vpc_peering_connection_id(id).send().await;
                done(deletion, &["InvalidVpcPeeringConnectionID.NotFound"], "delete the VPC peering")
            }
            Resource::IpForwarding(_) => routes::forward(client, Some(found), false).await.map(drop),
            Resource::RouteTable(_) => routes::delete(client, id).await,
            Resource::NatGateway(_) => Err(PROVIDER.refuse(id, UNSUPPORTED)),
        }
        .map(|()| Submission::new(id, None))
    }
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

    async fn create(account: &Account, spec: &NetworkSpec, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let range = ranges(spec).next().ok_or_else(|| PROVIDER.refuse(owner, "a VPC needs an IPv4 range"))?;
        let creation = Client::new(account.config()).create_vpc().cidr_block(range.to_string()).tag_specifications(owner_tags(ResourceType::Vpc, owner));
        creation.customize().config_override(once()).send().await.map(|created| created.vpc.and_then(|vpc| vpc.vpc_id)).map_err(write_error("create the VPC"))
    }

    async fn apply(_: &Account, client: &Client, found: &Observation<Self>, spec: &&NetworkSpec) -> Result<(), ProviderError> {
        for range in ranges(spec).filter(|range| !found.observed.prefixes.contains(&IpNet::V4(*range))) {
            let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).cidr_block(range.to_string());
            addition.send().await.map_err(write_error("add an address range to the VPC"))?;
        }
        Ok(())
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        done(client.delete_vpc().vpc_id(&found.identity.id).send().await, &["InvalidVpcID.NotFound"], "delete the VPC")
    }
}

#[async_trait]
impl Kind for Subnet {
    const FILTER: &'static str = "subnet-id";

    fn list(_: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> { subnets(&client, filters).map(|native| subnet(&native?)).boxed() }

    async fn create(account: &Account, wanted: &Self, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let (zone, range) = wanted.location.as_deref().zip(wanted.prefixes.first()).ok_or_else(|| missing(owner))?;
        let creation = Client::new(account.config()).create_subnet().vpc_id(&wanted.network).tag_specifications(owner_tags(ResourceType::Subnet, owner));
        let is_zone_id = zone.rsplit_once('-').is_some_and(|(_, last)| last.starts_with("az"));
        let creation = if is_zone_id { creation.availability_zone_id(zone) } else { creation.availability_zone(zone) };
        let creation = match range {
            IpNet::V4(range) => creation.cidr_block(range.to_string()),
            IpNet::V6(range) => creation.ipv6_cidr_block(range.to_string()).ipv6_native(true),
        };
        creation.customize().config_override(once()).send().await.map(|created| created.subnet.and_then(|subnet| subnet.subnet_id)).map_err(write_error("create the subnet"))
    }

    async fn delete(_: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        done(client.delete_subnet().subnet_id(&found.identity.id).send().await, &["InvalidSubnetID.NotFound"], "delete the subnet")
    }
}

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

// --- [REQUESTS]

fn done<T, E>(answer: Result<T, SdkError<E>>, settled: &[&str], operation: &'static str) -> Result<(), ProviderError>
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    match answer {
        Err(error) if !error.as_service_error().and_then(ProvideErrorMetadata::code).is_some_and(|code| settled.contains(&code)) => Err(write_error(operation)(error)),
        _ => Ok(()),
    }
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
