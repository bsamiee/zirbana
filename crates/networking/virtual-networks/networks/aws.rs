use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, ResourceType, SubnetCidrBlockStateCode, SubnetState, VpcCidrBlockStateCode, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode as Code, VpcState};
use futures::TryStreamExt;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{Native, Regional, filter, made, owner_tags};
use zirbana_accounts::{Kind, Location, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission};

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

// --- [NETWORKS]

#[async_trait]
impl Kind<Account> for Network {
    type Native = Regional<types::Vpc>;

    const ENDPOINT: &'static str = "vpc-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<types::Vpc>) -> Result<Observation<Self>, ProviderError> {
        let ipv4 = native.cidr_block_association_set().iter().filter(|range| range.cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
        let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&VpcCidrBlockStateCode::Associated));
        let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv4.filter_map(|range| range.cidr_block())).chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
        native.observation(native.state() == Some(&VpcState::Available), Self { prefixes, account: native.owner_id().map(str::to_owned), region: Some(native.region.clone()) })
    }

    async fn create(account: &Account, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        let range = ranges(spec).next().ok_or_else(|| PROVIDER.refuse(owner, "a VPC needs an IPv4 range"))?;
        let creation = account.writer(account.location()).create_vpc().cidr_block(range.to_string()).tag_specifications(owner_tags(ResourceType::Vpc, owner));
        made(creation.send().await.map_err(write_error("create the VPC"))?.vpc.and_then(|vpc| vpc.vpc_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, spec: &&NetworkSpec, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = account.writer(&found.location);
        for range in ranges(spec).filter(|range| !found.observed.prefixes.contains(&IpNet::V4(*range))) {
            let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).cidr_block(range.to_string());
            addition.send().await.map_err(write_error("add an address range to the VPC"))?;
        }
        Ok(None)
    }
}

#[async_trait]
impl Kind<Account> for Subnet {
    type Native = Regional<types::Subnet>;

    const ENDPOINT: &'static str = "subnet-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<types::Subnet>) -> Result<Observation<Self>, ProviderError> {
        let ipv6 = native.ipv6_cidr_block_association_set().iter().filter(|range| range.ipv6_cidr_block_state().and_then(|state| state.state()) == Some(&SubnetCidrBlockStateCode::Associated));
        let prefixes = prefixes(native.cidr_block().into_iter().chain(ipv6.filter_map(|range| range.ipv6_cidr_block())))?;
        let network = native.vpc_id().ok_or_else(|| missing(native.subnet_id().unwrap_or("a subnet")))?.to_owned();
        let subnet = Self { network, prefixes, location: native.availability_zone_id().map(str::to_owned), default: false };
        let found = native.observation(native.state() == Some(&SubnetState::Available), subnet)?;
        Ok(Observation { location: Location { zone: native.availability_zone().map(str::to_owned), ..found.location }, ..found })
    }

    async fn create(account: &Account, Segment { network, prefix, location }: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let zone = location.ok_or_else(|| PROVIDER.refuse(prefix, "a subnet needs an Availability Zone"))?;
        let creation = account.writer(account.location()).create_subnet().vpc_id(network).tag_specifications(owner_tags(ResourceType::Subnet, owner));
        let is_zone_id = zone.rsplit_once('-').is_some_and(|(_, last)| last.starts_with("az"));
        let creation = if is_zone_id { creation.availability_zone_id(zone) } else { creation.availability_zone(zone) };
        let creation = match prefix {
            IpNet::V4(range) => creation.cidr_block(range.to_string()),
            IpNet::V6(range) => creation.ipv6_cidr_block(range.to_string()).ipv6_native(true),
        };
        made(creation.send().await.map_err(write_error("create the subnet"))?.subnet.and_then(|subnet| subnet.subnet_id), owner)
    }
}

// --- [PEERINGS]

#[async_trait]
impl Kind<Account> for Peering {
    type Native = Regional<VpcPeeringConnection>;

    const ENDPOINT: &'static str = "vpc-peering-connection-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<VpcPeeringConnection>) -> Result<Observation<Self>, ProviderError> { peering(&native, false) }

    async fn recover(account: &Account, &Connection { network, remote, accepts, .. }: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let (requester, accepter) = if accepts { (remote, network) } else { (network, remote) };
        let ends = vec![filter("requester-vpc-info.vpc-id", requester), filter("accepter-vpc-info.vpc-id", accepter)];
        let found = VpcPeeringConnection::list(&Client::new(account.config()), Some(ends)).try_collect::<Vec<_>>().await?;
        let region = account.location().region.clone().unwrap_or_default();
        let found = PROVIDER.unique(owner, found)?.map(|native| peering(&Regional { region, native }, accepts)).transpose()?;
        Ok(found.map(|found| Observation { owner: found.owner.clone().or_else(|| accepts.then_some(Owner::Request(owner))), ..found }))
    }

    async fn create(account: &Account, Connection { network, remote, peer, accepts }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (!accepts).ok_or_else(|| PROVIDER.refuse(network, Refusal::State("the other network has not requested the peering yet")))?;
        let region = peer.region.as_deref().ok_or_else(|| PROVIDER.refuse(remote, "a peering needs the region of both networks"))?;
        let creation = account.writer(account.location()).create_vpc_peering_connection().vpc_id(network).peer_vpc_id(remote).peer_region(region).set_peer_owner_id(peer.account.clone());
        let created = creation.tag_specifications(owner_tags(ResourceType::VpcPeeringConnection, owner)).send().await.map_err(write_error("request the VPC peering"))?;
        made(created.vpc_peering_connection.and_then(|native| native.vpc_peering_connection_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = account.writer(&found.location).accept_vpc_peering_connection().vpc_peering_connection_id(&found.identity.id);
        call.send().await.map(|_| None).map_err(write_error("accept the VPC peering"))
    }
}

fn peering(native: &Regional<VpcPeeringConnection>, is_accepter: bool) -> Result<Observation<Peering>, ProviderError> {
    let ends = [native.requester_vpc_info(), native.accepter_vpc_info()].map(|end| end.and_then(|end| end.vpc_id()).unwrap_or_default().to_owned());
    let [network, remote] = ends;
    let (network, remote) = if is_accepter { (remote, network) } else { (network, remote) };
    let state = match native.status().and_then(|status| status.code()) {
        Some(Code::Active) => State::Active,
        Some(Code::PendingAcceptance | Code::Provisioning | Code::InitiatingRequest) => State::Pending,
        Some(Code::Deleting) => State::Deleting,
        code => State::Other(code.map_or_default(|code| code.as_str().to_owned())),
    };
    native.observation(state == State::Active, Peering { network, remote, state })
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
