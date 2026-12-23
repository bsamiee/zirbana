use core::error;
use std::sync::Arc;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::types::{Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, Tag, TagSpecification, Vpc, VpcCidrBlockStateCode, VpcState};
use aws_types::SdkConfig;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Provider, ProviderError};

use super::{Lookup, Network, NetworkSpec, SubnetSpec};
use crate::operations::{Operation, Outcome};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub(crate) client: Client,
    pub(crate) config: Arc<SdkConfig>,
}

impl Networks {
    #[must_use]
    pub fn new(config: SdkConfig) -> Self { Self { client: Client::new(&config), config: Arc::new(config) } }

    // --- [NETWORKS]

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let target = match lookup {
            Lookup::Id(id) => filter("vpc-id", id),
            Lookup::Owner(owner) => filter("tag:owner", owner),
        };
        let mut found = self.client.describe_vpcs().filters(target).into_paginator().items().send().try_collect().await.map_err(read_error("describe VPCs"))?;
        found.retain(|network| match lookup {
            Lookup::Id(id) => network.vpc_id().is_none_or(|actual| actual == id),
            Lookup::Owner(owner) => is_owned(network.tags(), owner),
        });
        let found = found.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, lookup.subject()))?;
        found.as_ref().map(|network| vpc(network, lookup.subject())).transpose()
    }

    pub async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let submitted = self
            .client
            .create_vpc()
            .cidr_block(network_range(spec)?.to_string())
            .tag_specifications(owner_tags(owner, ResourceType::Vpc, request))
            .customize()
            .config_override(once())
            .send()
            .await
            .map_err(write_error("create the VPC"))?;
        vpc(submitted.vpc().ok_or_else(|| missing(owner).unconfirmed())?, owner).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    pub(super) async fn delete(&self, network: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.client.delete_vpc().vpc_id(&network.id).customize().config_override(once()).send().await {
            Ok(_) => Ok(None),
            Err(error) => absent(error, "InvalidVpcID.NotFound", "delete the VPC"),
        }
    }

    // --- [SUBNETS]

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let request = match lookup {
            Lookup::Id(id) => self.client.describe_subnets().filters(filter("subnet-id", id)),
            Lookup::Owner(owner) => self.client.describe_subnets().filters(filter("tag:owner", owner)).filters(filter("vpc-id", &spec.parent.id)),
        };
        let mut found = request.into_paginator().items().send().try_collect().await.map_err(read_error("describe subnets"))?;
        found.retain(|subnet| match lookup {
            Lookup::Id(id) => subnet.subnet_id().is_none_or(|actual| actual == id),
            Lookup::Owner(owner) => is_owned(subnet.tags(), owner),
        });
        let subject = lookup.subject();
        let Some(found) = found.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, subject))? else { return Ok(None) };
        (found.vpc_id().ok_or_else(|| missing(subject))? == spec.parent.id).ok_or_else(|| refused(subject, "the subnet belongs to another VPC"))?;
        spec.location
            .is_none_or(|zone| [found.availability_zone(), found.availability_zone_id()].contains(&Some(zone)))
            .ok_or_else(|| refused(subject, "the subnet belongs to another Availability Zone"))?;
        subnet(&found, subject).map(Some)
    }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let zone = spec.location.ok_or_else(|| refused(owner, "a subnet requires an Availability Zone"))?;
        let zones = self.client.describe_availability_zones().send().await.map_err(read_error("resolve the subnet's Availability Zone"))?;
        let zone = zones
            .availability_zones()
            .iter()
            .filter(|available| [available.zone_id(), available.zone_name()].contains(&Some(zone)))
            .exactly_one()
            .ok()
            .and_then(|available| available.zone_id())
            .ok_or_else(|| missing(zone))?;
        let operation = self.client.create_subnet().vpc_id(&spec.parent.id).availability_zone_id(zone).tag_specifications(owner_tags(owner, ResourceType::Subnet, request));
        let submitted = match spec.prefix {
            IpNet::V4(prefix) => operation.cidr_block(prefix.to_string()),
            IpNet::V6(prefix) => operation.ipv6_cidr_block(prefix.to_string()).ipv6_native(true),
        }
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(write_error("create the subnet"))?;
        subnet(submitted.subnet().ok_or_else(|| missing(owner).unconfirmed())?, owner).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    pub(super) async fn delete_subnet(&self, _: &SubnetSpec<'_>, network: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.client.delete_subnet().subnet_id(&network.id).customize().config_override(once()).send().await {
            Ok(_) => Ok(None),
            Err(error) => absent(error, "InvalidSubnetID.NotFound", "delete the subnet"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODING]

fn vpc(network: &Vpc, subject: &str) -> Result<Network, ProviderError> {
    let id = network.vpc_id().ok_or_else(|| missing(subject))?;
    let ipv4 = network
        .cidr_block_association_set()
        .iter()
        .filter(|range| range.cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated))
        .filter_map(|range| range.cidr_block())
        .chain(network.cidr_block());
    let ipv6 = network
        .ipv6_cidr_block_association_set()
        .iter()
        .filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated))
        .filter_map(|range| range.ipv6_cidr_block());
    let prefixes = ipv4.chain(ipv6).map(str::parse).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode VPC prefixes"))?;
    Ok(Network { id: id.to_owned(), identity: id.to_owned(), revision: None, prefixes, ready: network.state() == Some(&VpcState::Available) })
}

fn subnet(found: &aws_sdk_ec2::types::Subnet, subject: &str) -> Result<Network, ProviderError> {
    let id = found.subnet_id().ok_or_else(|| missing(subject))?;
    let ipv6 = found
        .ipv6_cidr_block_association_set()
        .iter()
        .filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&SubnetCidrBlockStateCode::Associated))
        .filter_map(|range| range.ipv6_cidr_block());
    let prefixes = found.cidr_block().into_iter().chain(ipv6).map(str::parse).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode subnet prefixes"))?;
    Ok(Network { id: id.to_owned(), identity: id.to_owned(), revision: None, prefixes, ready: found.state() == Some(&SubnetState::Available) })
}

// --- [OWNERSHIP]

pub(crate) fn owner_tags(owner: &str, kind: ResourceType, request: Uuid) -> TagSpecification {
    TagSpecification::builder()
        .resource_type(kind)
        .set_tags(Some([("owner", owner), ("request", &request.to_string()), ("Name", owner)].into_iter().map(|(key, value)| Tag::builder().key(key).value(value).build()).collect()))
        .build()
}

pub(crate) fn is_owned(tags: &[Tag], owner: &str) -> bool { tags.iter().any(|tag| tag.key() == Some("owner") && tag.value() == Some(owner)) }

// --- [REQUESTS]

pub(super) fn network_range(spec: &NetworkSpec) -> Result<Ipv4Net, ProviderError> {
    match spec.prefixes.as_slice() {
        [IpNet::V4(prefix)] => Ok(*prefix),
        _ => Err(ProviderError::configuration(PROVIDER, spec.prefixes.iter().format(", "), "creation requires one IPv4 range")),
    }
}

pub(crate) fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }

pub(crate) fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

fn absent<E>(error: SdkError<E>, code: &str, operation: &'static str) -> Result<Option<Operation>, ProviderError>
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    match error.as_service_error().and_then(ProvideErrorMetadata::code) {
        Some(actual) if actual == code => Ok(None),
        _ => Err(write_error(operation)(error)),
    }
}

pub(crate) fn missing(resource: &str) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

pub(crate) fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
