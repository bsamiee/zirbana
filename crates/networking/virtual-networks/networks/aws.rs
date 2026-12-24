use core::error;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::types::{self, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, Tag, TagSpecification, VpcCidrBlockStateCode, VpcState};
use futures::future::join5;
use futures::{StreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Owner, Provider, ProviderError, Refusal, Submission};

use super::{Capability, Desired, Networks, Request, UNSUPPORTED, listed};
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

    fn list(&self) -> Discovery<'_, Resource> { self.discover(|config| listing(Client::new(&config))) }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let (client, lookup) = (&Client::new(self.config()), request.lookup());
        match &request.desired {
            Desired::Network(_) => PROVIDER.unique(lookup, vpcs(client, selection("vpc-id", lookup)).await?)?.map(|found| vpc(client, &found)).transpose(),
            Desired::Subnet { location, .. } => {
                let filters = selection("subnet-id", lookup).into_iter().chain([filter("vpc-id", request.network_id())]).collect();
                let Some(found) = PROVIDER.unique(lookup, subnets(client, filters).await?)? else { return Ok(None) };
                let zones = [found.availability_zone(), found.availability_zone_id()];
                location.is_none_or(|zone| zones.contains(&Some(zone))).ok_or_else(|| PROVIDER.refuse(lookup, "the subnet belongs to another Availability Zone"))?;
                subnet(&found).map(Some)
            }
            Desired::Firewall { subnets } => firewall::read(client, request, subnets).await,
            Desired::Peering { remote, accepts, .. } => peerings::read(client, request, remote, *accepts).await,
            Desired::IpForwarding { subnet, machine } => routes::ip_forwarding(client, request.network_id(), subnet, machine).await.map(Some),
            Desired::RouteTable { subnet, .. } => routes::read(client, request, subnet).await,
            Desired::Ingress { .. } | Desired::NatGateway { .. } => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, id: Uuid) -> Result<Submission, ProviderError> {
        let client = &Client::new(self.config());
        match &request.desired {
            Desired::Network(spec) => put_vpc(client, request.owner, spec, found).await,
            Desired::Subnet { prefix, location } => create_subnet(client, request, *prefix, location.unwrap_or_default()).await,
            Desired::Firewall { subnets } => firewall::put(client, request, subnets).await,
            Desired::Ingress { firewall, rule } => firewall::open(client, request.owner, firewall, *rule).await,
            Desired::Peering { remote, network, accepts } => peerings::put(client, request, (remote, network), *accepts, found).await,
            Desired::IpForwarding { .. } => routes::forward(client, found, true).await,
            Desired::RouteTable { subnet, routes, .. } => routes::put(client, request, subnet, routes, found, id).await,
            Desired::NatGateway { .. } => Err(PROVIDER.refuse(request.lookup(), UNSUPPORTED)),
        }
    }

    async fn mark(&self, found: &Observation<Resource>, owner: Uuid, _: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        Client::new(self.config()).create_tags().resources(id).tags(mark(owner)).send().await.map_err(write_error("mark the owner of the resource"))?;
        Ok(Submission::new(id, None))
    }

    async fn delete(&self, found: &Observation<Resource>, _: Uuid) -> Result<Submission, ProviderError> {
        let (client, id) = (&Client::new(self.config()), &found.identity.id);
        match &found.observed {
            Resource::Network(_) => done(client.delete_vpc().vpc_id(id).send().await, &["InvalidVpcID.NotFound"], "delete the VPC"),
            Resource::Subnet(_) => done(client.delete_subnet().subnet_id(id).send().await, &["InvalidSubnetID.NotFound"], "delete the subnet"),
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

fn listing(client: Client) -> Discovery<'static, Resource> {
    let found = async move {
        let all = Vec::new;
        let (vpcs, subnets, groups, peerings, tables) =
            join5(vpcs(&client, all()), subnets(&client, all()), security_groups(&client, all()), vpc_peerings(&client, all()), route_tables(&client, all())).await;
        [
            listed(vpcs, |native| vpc(&client, &native)),
            listed(subnets, |native| subnet(&native)),
            listed(groups, |native| firewall::group(&native, None)),
            listed(peerings.map(|found| found.into_iter().filter(peerings::is_live)), |native| peerings::peering(&native, None)),
            listed(tables, |native| routes::table(&native, None)),
        ]
    };
    stream::once(found).flat_map(|kinds| stream::iter(kinds.into_iter().flatten())).boxed()
}

macro_rules! listings {
    ($($name:ident($describe:ident) -> $native:ident, $operation:literal;)+) => {$(
        async fn $name(client: &Client, filters: Vec<Filter>) -> Result<Vec<types::$native>, ProviderError> {
            let request = client.$describe().set_filters((!filters.is_empty()).then_some(filters));
            request.into_paginator().items().send().try_collect().await.map_err(read_error($operation))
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

fn vpc(client: &Client, native: &types::Vpc) -> Result<Observation<Resource>, ProviderError> {
    let id = native.vpc_id().ok_or_else(|| missing("a VPC"))?;
    let ipv4 = native.cidr_block_association_set().iter().filter(|range| range.cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
    let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
    let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv4.filter_map(|range| range.cidr_block())).chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
    let network = Network { prefixes, account: native.owner_id().map(str::to_owned), region: client.config().region().map(ToString::to_string) };
    Ok(Observation::new(id, id, owner(native.tags()), native.state() == Some(&VpcState::Available), network.into()))
}

async fn put_vpc(client: &Client, owner: Uuid, spec: &NetworkSpec, found: Option<&Observation<Resource>>) -> Result<Submission, ProviderError> {
    let Some((vpc, held)) = found.and_then(|found| Some((&found.identity.id, &found.observed.try_as_network_ref()?.prefixes))) else {
        let range = ranges(spec).next().ok_or_else(|| PROVIDER.refuse(owner, "a VPC needs an IPv4 range"))?;
        let creation = client.create_vpc().cidr_block(range.to_string()).tag_specifications(marks(owner, ResourceType::Vpc));
        let created = creation.customize().config_override(once()).send().await.map_err(write_error("create the VPC"))?;
        let vpc = created.vpc().and_then(types::Vpc::vpc_id).ok_or_else(|| missing(owner).unconfirmed())?;
        return Ok(Submission::new(vpc, None));
    };
    for range in ranges(spec).filter(|range| !held.contains(&IpNet::V4(*range))) {
        client.associate_vpc_cidr_block().vpc_id(vpc).cidr_block(range.to_string()).send().await.map_err(write_error("add an address range to the VPC"))?;
    }
    Ok(Submission::new(vpc, None))
}

async fn create_subnet(client: &Client, request: &Request<'_>, prefix: IpNet, zone: &str) -> Result<Submission, ProviderError> {
    let creation = client.create_subnet().vpc_id(request.network_id()).tag_specifications(marks(request.owner, ResourceType::Subnet));
    let is_zone_id = zone.rsplit_once('-').is_some_and(|(_, last)| last.starts_with("az"));
    let creation = if is_zone_id { creation.availability_zone_id(zone) } else { creation.availability_zone(zone) };
    let created = match prefix {
        IpNet::V4(prefix) => creation.cidr_block(prefix.to_string()),
        IpNet::V6(prefix) => creation.ipv6_cidr_block(prefix.to_string()).ipv6_native(true),
    };
    let created = created.customize().config_override(once()).send().await.map_err(write_error("create the subnet"))?;
    let subnet = created.subnet().and_then(types::Subnet::subnet_id).ok_or_else(|| missing(request.owner).unconfirmed())?;
    Ok(Submission::new(subnet, None))
}

fn subnet(native: &types::Subnet) -> Result<Observation<Resource>, ProviderError> {
    let (id, network) = native.subnet_id().zip(native.vpc_id()).ok_or_else(|| missing("a subnet"))?;
    let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&SubnetCidrBlockStateCode::Associated));
    let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
    let subnet = Subnet { network: network.to_owned(), prefixes, location: native.availability_zone_id().map(str::to_owned), default: false };
    Ok(Observation::new(id, id, owner(native.tags()), native.state() == Some(&SubnetState::Available), subnet.into()))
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

// --- [OWNERSHIP]

fn mark(owner: Uuid) -> Tag { Tag::builder().key(Owner::KEY).value(owner.to_string()).build() }

fn marks(owner: Uuid, kind: ResourceType) -> TagSpecification { TagSpecification::builder().resource_type(kind).tags(mark(owner)).build() }

fn owner(tags: &[Tag]) -> Option<Owner> { Owner::among(tags.iter().filter_map(|tag| tag.key().zip(tag.value()))) }

// --- [REQUESTS]

fn selection(id: &str, lookup: Lookup<'_>) -> Vec<Filter> {
    vec![match lookup {
        Lookup::Id(value) => filter(id, value),
        Lookup::Owner(owner) => filter(&format!("tag:{}", Owner::KEY), &owner.to_string()),
    }]
}

fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }

fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

fn done<T, E>(answer: Result<T, SdkError<E>>, settled: &[&str], operation: &'static str) -> Result<(), ProviderError>
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    match answer {
        Err(error) if !error.as_service_error().and_then(ProvideErrorMetadata::code).is_some_and(|code| settled.contains(&code)) => Err(write_error(operation)(error)),
        _ => Ok(()),
    }
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
