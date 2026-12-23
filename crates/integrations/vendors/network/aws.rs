use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_ec2::types::{Filter, ResourceType, Subnet, SubnetCidrBlockStateCode, SubnetState, Tag, TagSpecification, Vpc, VpcCidrBlockStateCode, VpcState};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;

use super::Instance;
use crate::account::{Accounts, Provider};
use crate::errors::{VendorsError, aws_error, aws_mutation, sdk};

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts, region: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let listed = async |filter| client.describe_vpcs().filters(filter).into_paginator().items().send().try_collect().await.map_err(aws_error("describe VPCs"));
    let found = match existing {
        Some(id) => {
            let mut matched = listed(filter("vpc-id", id)).await?;
            matched.retain(|network| network.vpc_id().is_none_or(|actual| actual == id));
            matched
        }
        None => {
            let (current_result, legacy_result) = futures::join!(listed(filter("tag:owner", owner)), listed(filter("tag:zirbana-vendors", owner)));
            let current = current_result?;
            let legacy = legacy_result?;
            current.into_iter().chain(legacy).filter(|network| owned(network.tags(), owner)).unique_by(|network| network.vpc_id().map(str::to_owned)).collect()
        }
    };
    found.into_iter().at_most_one().map_err(|_| VendorsError::Ambiguous { provider: Provider::Aws, resource: owner.to_owned() })?.as_ref().map(|network| vpc(network, owner)).transpose()
}

pub(super) async fn create(accounts: &Accounts, region: &str, owner: &str, block: Ipv4Net, attempt: Uuid) -> Result<Instance, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let submitted = client
        .create_vpc()
        .cidr_block(block.to_string())
        .tag_specifications(ownership(owner, ResourceType::Vpc, attempt))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(aws_mutation("create the VPC"))?;
    vpc(submitted.vpc().ok_or_else(|| missing(owner).unconfirmed())?, owner).map_err(VendorsError::unconfirmed)
}

fn vpc(network: &Vpc, owner: &str) -> Result<Instance, VendorsError> {
    let id = network.vpc_id().ok_or_else(|| missing(owner))?;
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
    let prefixes = ipv4.chain(ipv6).map(str::parse).collect::<Result<_, _>>().map_err(sdk(Provider::Aws, "decode VPC prefixes"))?;
    Ok(Instance { id: id.to_owned(), identity: id.to_owned(), revision: None, prefixes, ready: network.state() == Some(&VpcState::Available) })
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts, region: &str, parent: &str, owner: &str, existing: Option<&str>, zone: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let listed = async |vpc, target| {
        let request = client.describe_subnets().filters(target);
        let request = match vpc {
            Some(vpc_id) => request.filters(filter("vpc-id", vpc_id)),
            None => request,
        };
        request.into_paginator().items().send().try_collect().await.map_err(aws_error("describe subnets"))
    };
    let found = match existing {
        Some(id) => {
            let mut matched = listed(None, filter("subnet-id", id)).await?;
            matched.retain(|subnet| subnet.subnet_id().is_none_or(|actual| actual == id));
            matched
        }
        None => {
            let (current_result, legacy_result) = futures::join!(listed(Some(parent), filter("tag:owner", owner)), listed(Some(parent), filter("tag:zirbana-vendors", owner)));
            let current = current_result?;
            let legacy = legacy_result?;
            current.into_iter().chain(legacy).filter(|subnet| owned(subnet.tags(), owner)).unique_by(|subnet| subnet.subnet_id().map(str::to_owned)).collect()
        }
    };
    match found.into_iter().at_most_one() {
        Ok(None) => Ok(None),
        Ok(Some(network)) => match network.vpc_id() {
            None => Err(missing(owner)),
            Some(vpc_id) if vpc_id != parent => Err(VendorsError::Configuration { provider: Provider::Aws, resource: owner.to_owned(), reason: "the subnet belongs to another VPC" }),
            Some(_) if zone.is_some_and(|expected| ![network.availability_zone(), network.availability_zone_id()].contains(&Some(expected))) => {
                Err(VendorsError::Configuration { provider: Provider::Aws, resource: owner.to_owned(), reason: "the subnet belongs to another availability zone" })
            }
            Some(_) => segment(&network, owner).map(Some),
        },
        Err(_) => Err(VendorsError::Ambiguous { provider: Provider::Aws, resource: owner.to_owned() }),
    }
}

pub(super) async fn create_subnet(accounts: &Accounts, region: &str, zone: &str, parent: &str, owner: &str, range: IpNet, attempt: Uuid) -> Result<Instance, VendorsError> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let zones = client.describe_availability_zones().send().await.map_err(aws_error("resolve the subnet's Availability Zone"))?;
    let location = zones.availability_zones().iter().filter(|available| [available.zone_id(), available.zone_name()].contains(&Some(zone))).exactly_one().map_err(|_| missing(zone))?;
    let id = location.zone_id().ok_or_else(|| missing(zone))?;
    let operation = client.create_subnet().vpc_id(parent).availability_zone_id(id).tag_specifications(ownership(owner, ResourceType::Subnet, attempt));
    let submitted = match range {
        IpNet::V4(prefix) => operation.cidr_block(prefix.to_string()),
        IpNet::V6(prefix) => operation.ipv6_cidr_block(prefix.to_string()).ipv6_native(true),
    }
    .customize()
    .config_override(once())
    .send()
    .await
    .map_err(aws_mutation("create the subnet"))?;
    segment(submitted.subnet().ok_or_else(|| missing(owner).unconfirmed())?, owner).map_err(VendorsError::unconfirmed)
}

fn segment(subnet: &Subnet, owner: &str) -> Result<Instance, VendorsError> {
    let id = subnet.subnet_id().ok_or_else(|| missing(owner))?;
    let ipv6 = subnet
        .ipv6_cidr_block_association_set()
        .iter()
        .filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&SubnetCidrBlockStateCode::Associated))
        .filter_map(|range| range.ipv6_cidr_block());
    let prefixes = subnet.cidr_block().into_iter().chain(ipv6).map(str::parse).collect::<Result<_, _>>().map_err(sdk(Provider::Aws, "decode subnet prefixes"))?;
    Ok(Instance { id: id.to_owned(), identity: id.to_owned(), revision: None, prefixes, ready: subnet.state() == Some(&SubnetState::Available) })
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

pub(super) fn ownership(owner: &str, kind: ResourceType, attempt: Uuid) -> TagSpecification {
    TagSpecification::builder()
        .resource_type(kind)
        .tags(Tag::builder().key("owner").value(owner).build())
        .tags(Tag::builder().key("attempt").value(attempt.to_string()).build())
        .tags(Tag::builder().key("Name").value(owner).build())
        .build()
}

pub(super) fn owned(tags: &[Tag], owner: &str) -> bool {
    let tag = |name| tags.iter().find(|tag| tag.key() == Some(name)).and_then(Tag::value);
    tag("owner").or_else(|| tag("zirbana-vendors")) == Some(owner)
}

pub(super) async fn retire(accounts: &Accounts, region: &str, id: &str, subnet: bool) -> Result<(), VendorsError> {
    let client = Client::new(&accounts.aws(region, id).await?);
    if subnet {
        client
            .delete_subnet()
            .subnet_id(id)
            .customize()
            .config_override(once())
            .send()
            .await
            .map(|_| ())
            .or_else(|error| ignore_missing(error, "InvalidSubnetID.NotFound", "delete the owned subnet"))
    } else {
        client
            .delete_vpc()
            .vpc_id(id)
            .customize()
            .config_override(once())
            .send()
            .await
            .map(|_| ())
            .or_else(|error| ignore_missing(error, "InvalidVpcID.NotFound", "delete the owned VPC"))
    }
}

fn ignore_missing<E>(error: SdkError<E>, code: &str, operation: &'static str) -> Result<(), VendorsError>
where E: ProvideErrorMetadata + core::error::Error + Send + Sync + 'static {
    (error.as_service_error().and_then(ProvideErrorMetadata::code) == Some(code)).then_some(()).ok_or_else(|| aws_mutation(operation)(error))
}

fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }

pub(super) fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

fn missing(target: &str) -> VendorsError { VendorsError::Incomplete { provider: Provider::Aws, resource: target.to_owned() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod routes;
