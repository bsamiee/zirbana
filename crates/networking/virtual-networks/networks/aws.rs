use core::error;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::types::{self, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, Tag, TagSpecification, VpcCidrBlockStateCode, VpcState};
use futures::future::join5;
use futures::{StreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Scope, Submission};

use super::{Capability, Desired, NetworkProvider, Request, listed};
use crate::resources::{Network, Resource, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod peerings;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    account: Account,
    client: Client,
    once: Client,
}

impl Networks {
    #[must_use]
    pub fn new(account: Account) -> Self {
        let once = Client::new(&account.config().to_builder().retry_config(RetryConfig::disabled()).build());
        let client = Client::new(account.config());
        Self { account, client, once }
    }

    fn listing(self) -> Discovery<'static, Resource> {
        let found = async move {
            let all = Vec::new;
            let (vpcs, subnets, groups, peerings, tables) = join5(self.vpcs(all()), self.subnets(all()), self.security_groups(all()), self.vpc_peerings(all()), self.route_tables(all())).await;
            [
                listed(vpcs, |native| self.vpc(&native)),
                listed(subnets, |native| subnet(&native)),
                listed(groups, |native| firewall::group(&native, None)),
                listed(peerings.map(|found| found.into_iter().filter(peerings::is_live)), |native| peerings::peering(&native, None)),
                listed(tables, |native| routes::table(&native, None)),
            ]
        };
        stream::once(found).flat_map(|kinds| stream::iter(kinds.into_iter().flatten())).boxed()
    }
}

#[async_trait]
impl Scope for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.account.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.account.account().await }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl NetworkProvider for Networks {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::HoldsTables | Capability::RoutesPeerings) }

    fn marks(&self, resource: &Resource) -> bool { !matches!(resource, Resource::Ingress(_) | Resource::IpForwarding(_)) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let refused = |refusal: Refusal| Err(PROVIDER.refuse(spec.prefixes.iter().format(", "), refusal));
        match () {
            () if spec.prefixes.is_empty() || ranges(spec).count() < spec.prefixes.len() => refused(Refusal::Unsupported("a VPC needs IPv4 ranges alone")),
            () if spec.subnets.values().any(|subnet| subnet.source == Source::Create && subnet.location.is_none()) => refused(Refusal::Invalid("a subnet needs an Availability Zone")),
            () if spec.subnets.values().any(|subnet| subnet.nat.is_some()) => refused(Refusal::Unsupported("NAT gateways are deployed through DigitalOcean")),
            () => Ok(()),
        }
    }

    fn discover(&self) -> Discovery<'_, Resource> { self.account.discover(|config| Self::new(Account::new(&config, Location::default())).listing()) }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let lookup = request.lookup();
        match &request.desired {
            Desired::Network(_) => PROVIDER.unique(lookup, self.vpcs(selection("vpc-id", lookup)).await?)?.map(|found| self.vpc(&found)).transpose(),
            Desired::Subnet { location, .. } => {
                let filters = selection("subnet-id", lookup).into_iter().chain([filter("vpc-id", request.network_id())]).collect();
                let Some(found) = PROVIDER.unique(lookup, self.subnets(filters).await?)? else { return Ok(None) };
                let zones = [found.availability_zone(), found.availability_zone_id()];
                location.is_none_or(|zone| zones.contains(&Some(zone))).ok_or_else(|| PROVIDER.refuse(lookup, "the subnet belongs to another Availability Zone"))?;
                subnet(&found).map(Some)
            }
            Desired::Firewall { subnets } => self.firewall(request, subnets).await,
            Desired::Peering { remote, accepts, .. } => self.peering(request, remote, *accepts).await,
            Desired::IpForwarding { subnet, machine } => self.ip_forwarding(request.network_id(), subnet, machine).await.map(Some),
            Desired::RouteTable { subnet, .. } => self.route_table(request, subnet).await,
            Desired::Ingress { .. } | Desired::NatGateway { .. } => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, id: Uuid) -> Result<Submission, ProviderError> {
        match &request.desired {
            Desired::Network(spec) => self.put_vpc(request.owner, spec, found).await,
            Desired::Subnet { prefix, location } if found.is_none() => self.create_subnet(request, *prefix, location.unwrap_or_default()).await,
            Desired::Firewall { subnets } => self.put_firewall(request, subnets).await,
            Desired::Ingress { firewall, rule } => self.open(request.owner, firewall, *rule).await,
            Desired::Peering { remote, network, accepts } => self.put_peering(request, (remote, network), *accepts, found).await,
            Desired::IpForwarding { .. } => self.forward(found, true).await,
            Desired::RouteTable { subnet, routes, .. } => self.put_routes(request, subnet, routes, found, id).await,
            Desired::Subnet { .. } | Desired::NatGateway { .. } => Err(PROVIDER.refuse(request.lookup(), Refusal::Unsupported("its address range cannot change"))),
        }
    }

    async fn mark(&self, found: &Observation<Resource>, owner: Uuid, _: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        self.once.create_tags().resources(id).tags(mark(owner)).send().await.map_err(write_error("mark the owner of the resource"))?;
        Ok(Submission::new(id, None))
    }

    async fn delete(&self, found: &Observation<Resource>, _: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        match &found.observed {
            Resource::Network(_) => done(self.once.delete_vpc().vpc_id(id).send().await, &["InvalidVpcID.NotFound"], "delete the VPC"),
            Resource::Subnet(_) => done(self.once.delete_subnet().subnet_id(id).send().await, &["InvalidSubnetID.NotFound"], "delete the subnet"),
            Resource::Firewall(firewall) => self.close_firewall(found, firewall).await,
            Resource::Ingress(rule) => self.close(id, [*rule]).await,
            Resource::Peering(_) => {
                let deletion = self.once.delete_vpc_peering_connection().vpc_peering_connection_id(id).send().await;
                done(deletion, &["InvalidVpcPeeringConnectionID.NotFound"], "delete the VPC peering")
            }
            Resource::IpForwarding(_) => self.forward(Some(found), false).await.map(drop),
            Resource::RouteTable(table) => self.delete_table(id, table).await,
            Resource::NatGateway(_) => Err(PROVIDER.refuse(id, Refusal::Unsupported("NAT gateways are deployed through DigitalOcean"))),
        }
        .map(|()| Submission::new(id, None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LISTINGS]

macro_rules! listings {
    ($($name:ident($describe:ident) -> $native:ident, $operation:literal;)+) => {
        impl Networks {$(
            async fn $name(&self, filters: Vec<Filter>) -> Result<Vec<types::$native>, ProviderError> {
                let request = self.client.$describe().set_filters((!filters.is_empty()).then_some(filters));
                request.into_paginator().items().send().try_collect().await.map_err(read_error($operation))
            }
        )+}
    };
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

impl Networks {
    fn vpc(&self, native: &types::Vpc) -> Result<Observation<Resource>, ProviderError> {
        let id = native.vpc_id().ok_or_else(|| missing("a VPC"))?;
        let ipv4 = native.cidr_block_association_set().iter().filter(|range| range.cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
        let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
        let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv4.filter_map(|range| range.cidr_block())).chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
        let network = Network { prefixes, account: native.owner_id().map(str::to_owned), region: self.location().region.clone() };
        Ok(Observation::new(id, id, owner(native.tags()), native.state() == Some(&VpcState::Available), network.into()))
    }

    async fn put_vpc(&self, owner: Uuid, spec: &NetworkSpec, found: Option<&Observation<Resource>>) -> Result<Submission, ProviderError> {
        let held = found.and_then(|found| Some((&found.identity.id, &found.observed.try_as_network_ref()?.prefixes)));
        let Some((vpc, held)) = held else {
            let range = ranges(spec).next().ok_or_else(|| PROVIDER.refuse(owner, "a VPC needs an IPv4 range"))?;
            let creation = self.once.create_vpc().cidr_block(range.to_string()).tag_specifications(marks(owner, ResourceType::Vpc));
            let created = creation.send().await.map_err(write_error("create the VPC"))?;
            let vpc = created.vpc().and_then(types::Vpc::vpc_id).ok_or_else(|| missing(owner).unconfirmed())?;
            return Ok(Submission::new(vpc, None));
        };
        held.is_subset(&spec.prefixes).ok_or_else(|| PROVIDER.refuse(vpc, Refusal::State("its owner holds a VPC of other address ranges")))?;
        for range in ranges(spec).filter(|range| !held.contains(&IpNet::V4(*range))) {
            self.once.associate_vpc_cidr_block().vpc_id(vpc).cidr_block(range.to_string()).send().await.map_err(write_error("add an address range to the VPC"))?;
        }
        Ok(Submission::new(vpc, None))
    }

    async fn create_subnet(&self, request: &Request<'_>, prefix: IpNet, zone: &str) -> Result<Submission, ProviderError> {
        let creation = self.once.create_subnet().vpc_id(request.network_id()).tag_specifications(marks(request.owner, ResourceType::Subnet));
        let is_zone_id = zone.rsplit_once('-').is_some_and(|(_, last)| last.starts_with("az"));
        let creation = if is_zone_id { creation.availability_zone_id(zone) } else { creation.availability_zone(zone) };
        let created = match prefix {
            IpNet::V4(prefix) => creation.cidr_block(prefix.to_string()),
            IpNet::V6(prefix) => creation.ipv6_cidr_block(prefix.to_string()).ipv6_native(true),
        };
        let created = created.send().await.map_err(write_error("create the subnet"))?;
        let subnet = created.subnet().and_then(types::Subnet::subnet_id).ok_or_else(|| missing(request.owner).unconfirmed())?;
        Ok(Submission::new(subnet, None))
    }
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

fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

fn done<T, E>(answer: Result<T, SdkError<E>>, settled: &[&str], operation: &'static str) -> Result<(), ProviderError>
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    match answer {
        Err(error) if !error.as_service_error().and_then(ProvideErrorMetadata::code).is_some_and(|code| settled.contains(&code)) => Err(write_error(operation)(error)),
        _ => Ok(()),
    }
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
