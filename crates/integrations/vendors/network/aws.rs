use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::types::{Filter, ResourceType, Subnet, SubnetCidrBlockStateCode, SubnetState, Tag, TagSpecification, Vpc, VpcCidrBlockStateCode, VpcState};
use ipnet::{IpNet, Ipv4Net};

use super::{Error, Instance};
use crate::account::{Accounts, Provider};
use crate::error::sdk;

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts<'_>, region: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let mut found = client.describe_vpcs().filters(existing.map_or_else(|| owner_filter(owner), |id| filter("vpc-id", id))).into_paginator().items().send();
    let first = found.try_next().await.map_err(sdk(Provider::Aws, "describe VPCs"))?;
    match (first, found.try_next().await.map_err(sdk(Provider::Aws, "describe VPCs"))?) {
        (None, None) => Ok(None),
        (Some(network), None) => vpc(&network, owner).map(Some),
        (_, Some(_)) => Err(Error::Ambiguous { provider: Provider::Aws, resource: owner.to_owned() }),
    }
}

pub(super) async fn create(accounts: &Accounts<'_>, region: &str, owner: &str, block: Ipv4Net) -> Result<Instance, Error> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let submitted = client
        .create_vpc()
        .cidr_block(block.to_string())
        .tag_specifications(ownership(owner, ResourceType::Vpc))
        .customize()
        .config_override(Builder::new().retry_config(RetryConfig::disabled()))
        .send()
        .await
        .map_err(sdk(Provider::Aws, "create the VPC"))?;
    vpc(submitted.vpc().ok_or_else(|| missing(owner))?, owner)
}

fn vpc(network: &Vpc, owner: &str) -> Result<Instance, Error> {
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
    Ok(Instance { id: id.to_owned(), identity: id.to_owned(), prefixes, ready: network.state() == Some(&VpcState::Available) })
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts<'_>, region: &str, parent: &str, owner: &str, existing: Option<&str>, zone: Option<&str>) -> Result<Option<Instance>, Error> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let mut found =
        client.describe_subnets().set_filters(Some(vec![filter("vpc-id", parent), existing.map_or_else(|| owner_filter(owner), |id| filter("subnet-id", id))])).into_paginator().items().send();
    let first = found.try_next().await.map_err(sdk(Provider::Aws, "describe subnets"))?;
    match (first, found.try_next().await.map_err(sdk(Provider::Aws, "describe subnets"))?) {
        (None, None) => Ok(None),
        (Some(network), None) if zone.is_none_or(|expected| network.availability_zone() == Some(expected)) => segment(&network, owner).map(Some),
        (Some(_), None) => Err(Error::Configuration { provider: Provider::Aws, resource: owner.to_owned(), reason: "the subnet belongs to another availability zone" }),
        (_, Some(_)) => Err(Error::Ambiguous { provider: Provider::Aws, resource: owner.to_owned() }),
    }
}

pub(super) async fn create_subnet(accounts: &Accounts<'_>, region: &str, zone: &str, parent: &str, owner: &str, range: IpNet) -> Result<Instance, Error> {
    let client = Client::new(&accounts.aws(region, owner).await?);
    let operation = client.create_subnet().vpc_id(parent).availability_zone(zone).tag_specifications(ownership(owner, ResourceType::Subnet));
    let submitted = match range {
        IpNet::V4(prefix) => operation.cidr_block(prefix.to_string()),
        IpNet::V6(prefix) => operation.ipv6_cidr_block(prefix.to_string()).ipv6_native(true),
    }
    .customize()
    .config_override(Builder::new().retry_config(RetryConfig::disabled()))
    .send()
    .await
    .map_err(sdk(Provider::Aws, "create the subnet"))?;
    segment(submitted.subnet().ok_or_else(|| missing(owner))?, owner)
}

fn segment(subnet: &Subnet, owner: &str) -> Result<Instance, Error> {
    let id = subnet.subnet_id().ok_or_else(|| missing(owner))?;
    let ipv6 = subnet
        .ipv6_cidr_block_association_set()
        .iter()
        .filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&SubnetCidrBlockStateCode::Associated))
        .filter_map(|range| range.ipv6_cidr_block());
    let prefixes = subnet.cidr_block().into_iter().chain(ipv6).map(str::parse).collect::<Result<_, _>>().map_err(sdk(Provider::Aws, "decode subnet prefixes"))?;
    Ok(Instance { id: id.to_owned(), identity: id.to_owned(), prefixes, ready: subnet.state() == Some(&SubnetState::Available) })
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

fn ownership(owner: &str, kind: ResourceType) -> TagSpecification {
    TagSpecification::builder().resource_type(kind).tags(Tag::builder().key(env!("CARGO_PKG_NAME")).value(owner).build()).tags(Tag::builder().key("Name").value(owner).build()).build()
}

fn owner_filter(owner: &str) -> Filter { filter(concat!("tag:", env!("CARGO_PKG_NAME")), owner) }

fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

fn missing(target: &str) -> Error { Error::Incomplete { provider: Provider::Aws, resource: target.to_owned() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod routes;
