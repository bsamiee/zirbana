use core::net::{IpAddr, Ipv4Addr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, VpcCidrBlockStateCode, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode as PeeringCode, VpcState,
};
use futures::TryStreamExt;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{Native, Regional, made, owner_tags};
use zirbana_accounts::{Kind, Location, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Networks, Reach, each};
use crate::resources::{Connection, Network, Peering, Segment, State, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

const PRIVATE: [IpNet; 3] =
    [IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8), IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12), IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16)];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Account {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let created = || spec.prefixes.iter().filter(|_| spec.source == Source::Create);
        let refusal = match () {
            () if spec.source == Source::Create && spec.prefixes.is_empty() || created().any(|range| matches!(range, IpNet::V6(_))) => Some(Refusal::Unsupported("a VPC is made of IPv4 ranges alone")),
            () if !created().all(is_block) => Some(Refusal::Invalid("a VPC range is a /16 to a /28 and starts at its first address")),
            () if !created().filter_map(private_block).all_equal() => Some(Refusal::Unsupported("a VPC holds ranges of one private block, 10/8, 172.16/12 or 192.168/16")),
            () => None,
        };
        refusal.map_or(Ok(()), |refusal| Err(PROVIDER.refuse(spec.prefixes.iter().format(", "), refusal)))?;
        let mut subnets = spec.subnets.iter().filter(|(_, subnet)| subnet.source == Source::Create).map(|(range, _)| range);
        let misplaced = subnets.find(|range| !is_block(range) || !spec.prefixes.iter().any(|held| held.contains(*range)));
        misplaced
            .map_or(Ok(()), |range| Err(PROVIDER.refuse(range, Refusal::Invalid("a subnet is a /16 to a /28 inside its VPC and starts at its first address, or an IPv6 /44 to /64 in steps of four"))))
    }

    fn routes_peerings(&self) -> bool { true }

    fn admits(&self) -> Reach { Reach::Network }
}

fn is_block(range: &IpNet) -> bool {
    let is_sized = match range {
        IpNet::V4(_) => (16..=28).contains(&range.prefix_len()),
        IpNet::V6(_) => (44..=64).contains(&range.prefix_len()) && range.prefix_len().is_multiple_of(4),
    };
    is_sized && *range == range.trunc()
}

fn private_block(range: &IpNet) -> Option<&'static IpNet> { PRIVATE.iter().find(|block| block.contains(range)) }

fn prefixes<'range>(ranges: impl IntoIterator<Item = &'range str>) -> Result<BTreeSet<IpNet>, ProviderError> {
    ranges.into_iter().map(str::parse).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

// --- [NETWORKS]

#[async_trait]
impl Kind<Account> for Network {
    type Native = Regional<types::Vpc>;

    const ENDPOINT: &'static str = "vpc-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<types::Vpc>) -> Result<Observation<Self>, ProviderError> {
        let ipv4 = native.cidr_block_association_set().iter().map(|held| (held.cidr_block(), held.cidr_block_state()));
        let ipv6 = native.ipv6_cidr_block_association_set().iter().map(|held| (held.ipv6_cidr_block(), held.ipv6_cidr_block_state()));
        let ranges = ipv4.chain(ipv6).filter_map(|(range, state)| Some((range?, state?.state()?, state?))).collect_vec();
        let associated = ranges.iter().filter(|(_, code, _)| **code == VpcCidrBlockStateCode::Associated).map(|(range, ..)| *range).collect::<BTreeSet<_>>();
        let is_changing = ranges.iter().any(|(_, code, _)| matches!(code, VpcCidrBlockStateCode::Associating | VpcCidrBlockStateCode::Disassociating | VpcCidrBlockStateCode::Failing));
        let failed = ranges.iter().find(|(range, code, _)| **code == VpcCidrBlockStateCode::Failed && !associated.contains(range));
        let failure = failed.map(|(range, code, state)| format!("{range}: {}", state.status_message().unwrap_or(code.as_str())));
        let network = Self { prefixes: prefixes(associated)?, account: native.owner_id().map(str::to_owned), region: Some(native.region.clone()), default: false };
        Ok(Observation { failure, ..native.observation(native.state() == Some(&VpcState::Available) && !is_changing, network)? })
    }

    async fn create(account: &Account, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        let primary = spec.prefixes.iter().min_by_key(|range| private_block(range).is_none()).ok_or_else(|| PROVIDER.refuse(owner, "a VPC needs an IPv4 range"))?;
        let creation = account.writer(account.location()).create_vpc().cidr_block(primary.to_string()).tag_specifications(owner_tags(ResourceType::Vpc, owner));
        made(creation.send().await.map_err(write_error("create the VPC"))?.vpc.and_then(|vpc| vpc.vpc_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, spec: &&NetworkSpec, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = account.writer(&found.location);
        let additions = spec.prefixes.difference(&found.observed.prefixes).map(async |range| match range {
            IpNet::V4(range) => {
                let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).cidr_block(range.to_string());
                addition.send().await.map(drop).map_err(write_error("add an address range to the VPC"))
            }
            IpNet::V6(_) => Err(PROVIDER.refuse(range, Refusal::Unsupported("the provider assigns the IPv6 ranges of a VPC"))),
        });
        each(false, additions).await.map(|_| None)
    }
}

#[async_trait]
impl Kind<Account> for Subnet {
    type Native = Regional<types::Subnet>;

    const ENDPOINT: &'static str = "subnet-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(account: &Account, native: Regional<types::Subnet>) -> Result<Observation<Self>, ProviderError> {
        let ipv6 = native.ipv6_cidr_block_association_set().iter().filter_map(|held| Some((held.ipv6_cidr_block()?, held.ipv6_cidr_block_state()?.state()?)));
        let ipv6 = ipv6.filter(|(_, code)| matches!(code, SubnetCidrBlockStateCode::Associated | SubnetCidrBlockStateCode::Associating)).collect_vec();
        let is_ready = native.state() == Some(&SubnetState::Available) && ipv6.iter().all(|(_, code)| **code == SubnetCidrBlockStateCode::Associated);
        let failure = native.state().filter(|state| matches!(state, SubnetState::Failed | SubnetState::FailedInsufficientCapacity)).map(|state| state.as_str().to_owned());
        let zones = [native.availability_zone_id(), native.availability_zone()];
        let zone = account.zone(zones);
        let subnet = Self {
            network: native.vpc_id().ok_or_else(|| missing(native.subnet_id().unwrap_or("a subnet")))?.to_owned(),
            prefixes: prefixes(native.cidr_block().into_iter().chain(ipv6.iter().map(|(range, _)| *range)))?,
            location: zones.into_iter().flatten().find(|name| zone.as_deref() != Some(*name)).map(str::to_owned),
            default: false,
        };
        let found = native.observation(is_ready, subnet)?;
        Ok(Observation { location: Location { zone, ..found.location }, failure, ..found })
    }

    async fn create(account: &Account, Segment { network, prefix, location }: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let region = account.region()?;
        let (name, id) = match location.map(str::to_owned).or_else(|| account.location().zone.clone()) {
            Some(zone) if zone.starts_with(region) => (Some(zone), None),
            id => (None, id),
        };
        let creation = account.writer(account.location()).create_subnet().vpc_id(network).set_availability_zone(name).set_availability_zone_id(id);
        let creation = match prefix {
            IpNet::V4(range) => creation.cidr_block(range.to_string()),
            IpNet::V6(range) => creation.ipv6_cidr_block(range.to_string()).ipv6_native(true),
        };
        let created = creation.tag_specifications(owner_tags(ResourceType::Subnet, owner)).send().await.map_err(write_error("create the subnet"))?;
        made(created.subnet.and_then(|subnet| subnet.subnet_id), owner)
    }
}

// --- [PEERINGS]

#[async_trait]
impl Kind<Account> for Peering {
    type Native = Regional<VpcPeeringConnection>;

    const ENDPOINT: &'static str = "vpc-peering-connection-id";
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Account, native: Regional<VpcPeeringConnection>) -> Result<Observation<Self>, ProviderError> { peering(&native, None) }

    async fn recover(account: &Account, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let ends = ["requester-vpc-info.vpc-id", "accepter-vpc-info.vpc-id"].map(|end| Filter::builder().name(end).values(wanted.network).values(wanted.remote).build());
        let natives = VpcPeeringConnection::list(&Client::new(account.config()), Some(ends.into())).try_collect::<Vec<_>>().await?;
        let is_visible = |native: &VpcPeeringConnection| !wanted.accepts || code(native) != Some(&PeeringCode::InitiatingRequest);
        let Some(native) = PROVIDER.unique(owner, natives)?.filter(is_visible) else { return Ok(None) };
        let found = peering(&Regional { region: account.region()?.to_owned(), native }, Some(wanted.network))?;
        let is_asked = wanted.accepts && found.observed.state == State::Pending;
        Ok(Some(Observation { owner: found.owner.clone().or_else(|| is_asked.then_some(Owner::Request(owner))), ..found }))
    }

    async fn create(account: &Account, Connection { network, remote, peer, accepts }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        if accepts {
            return Ok(Submission { id: None, operation: None });
        }
        let creation = account.writer(account.location()).create_vpc_peering_connection().vpc_id(network).peer_vpc_id(remote);
        let creation = creation.set_peer_region(peer.region.clone()).set_peer_owner_id(peer.account.clone()).tag_specifications(owner_tags(ResourceType::VpcPeeringConnection, owner));
        let created = creation.send().await.map_err(write_error("request the VPC peering"))?;
        made(created.vpc_peering_connection.and_then(|native| native.vpc_peering_connection_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = account.writer(&found.location).accept_vpc_peering_connection().vpc_peering_connection_id(&found.identity.id);
        call.send().await.map(|_| None).map_err(write_error("accept the VPC peering"))
    }
}

// --- [OBSERVATIONS]

fn code(native: &VpcPeeringConnection) -> Option<&PeeringCode> { native.status()?.code() }

fn peering(native: &Regional<VpcPeeringConnection>, seen_from: Option<&str>) -> Result<Observation<Peering>, ProviderError> {
    let ends = native.requester_vpc_info().and_then(|end| end.vpc_id()).zip(native.accepter_vpc_info().and_then(|end| end.vpc_id()));
    let (requester, accepter) = ends.ok_or_else(|| missing(native.vpc_peering_connection_id().unwrap_or("a VPC peering")))?;
    let (network, remote) = if seen_from == Some(accepter) { (accepter, requester) } else { (requester, accepter) };
    let state = match code(native) {
        Some(PeeringCode::Active | PeeringCode::Provisioning) => State::Active,
        Some(PeeringCode::Deleting) => State::Deleting,
        _ => State::Pending,
    };
    native.observation(code(native) == Some(&PeeringCode::Active), Peering { network: network.to_owned(), remote: remote.to_owned(), state })
}
