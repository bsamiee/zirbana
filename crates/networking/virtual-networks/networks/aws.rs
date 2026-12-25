use core::net::IpAddr;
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
use zirbana_accounts::ec2::{Native, Regional, filter, made, owner_tags};
use zirbana_accounts::{Identity, Kind, Location, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Networks, Reach, each, looped};
use crate::resources::{Connection, Network, Occupant, Peering, Segment, State, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Account {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let ranges = &spec.prefixes;
        let faults = [
            (ranges.is_empty() || ranges.iter().any(|range| range.addr().is_ipv6())).then_some(Refusal::Unsupported("a VPC is made of IPv4 ranges alone")),
            (!ranges.iter().all(is_block)).then_some(Refusal::Invalid("a VPC range is a /16 to a /28 and starts at its first address")),
            (!ranges.iter().filter_map(private_block).all_equal()).then_some(Refusal::Unsupported("a VPC holds ranges of one private block, 10/8, 172.16/12 or 192.168/16")),
        ];
        let fault = faults.into_iter().flatten().next().filter(|_| spec.source == Source::Create).map(|refusal| PROVIDER.refuse(ranges.iter().format(", "), refusal));
        let misfit = spec.subnets.iter().find(|(range, subnet)| subnet.source == Source::Create && !is_block(range));
        let misfit = misfit.map(|(range, _)| PROVIDER.refuse(range, Refusal::Invalid("a subnet is a /16 to a /28 that starts at its first address, or an IPv6 /44 to /64 in steps of four")));
        fault.or(misfit).or_else(|| looped(PROVIDER, spec)).map_or(Ok(()), Err)
    }

    fn routes_peerings(&self) -> bool { true }

    fn admits(&self) -> Reach { Reach::Network }

    async fn occupants(&self, _: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError> {
        let interfaces = types::NetworkInterface::list(&Client::new(self.config()), Some(vec![filter("subnet-id", subnet)]));
        let occupants = interfaces.and_then(async |held| {
            let id = held.network_interface_id().ok_or_else(|| missing("a network interface"))?;
            let machine = held.attachment().and_then(|attached| attached.instance_id());
            let described = held.description().filter(|text| !text.is_empty()).map_or_else(|| id.to_owned(), |text| format!("{id} ({text})"));
            Ok(machine.map_or(Occupant::Other(described), |machine| Occupant::Machine(Identity { id: machine.to_owned(), immutable: machine.to_owned() })))
        });
        occupants.try_collect().await
    }
}

fn is_block(range: &IpNet) -> bool {
    let is_sized = match range {
        IpNet::V4(_) => (16..=28).contains(&range.prefix_len()),
        IpNet::V6(_) => (44..=64).contains(&range.prefix_len()) && range.prefix_len().is_multiple_of(4),
    };
    is_sized && *range == range.trunc()
}

fn private_block(range: &IpNet) -> Option<u8> {
    match range.addr() {
        IpAddr::V4(address) if address.is_private() => Some(address.octets()[0]),
        _ => None,
    }
}

fn prefixes<'range>(ranges: impl IntoIterator<Item = &'range str>) -> Result<BTreeSet<IpNet>, ProviderError> {
    ranges.into_iter().map(str::parse).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))
}

fn held_ranges(subnet: &types::Subnet) -> impl Iterator<Item = &str> {
    let held = subnet.ipv6_cidr_block_association_set().iter().filter(|held| {
        let code = held.ipv6_cidr_block_state().and_then(|state| state.state());
        matches!(code, Some(SubnetCidrBlockStateCode::Associated | SubnetCidrBlockStateCode::Associating))
    });
    subnet.cidr_block().into_iter().chain(held.filter_map(|held| held.ipv6_cidr_block()))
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
        let primary = spec.prefixes.iter().min_by_key(|range| private_block(range).is_none()).map(ToString::to_string);
        let creation = account.writer(account.location()).create_vpc().set_cidr_block(primary).tag_specifications(owner_tags(ResourceType::Vpc, owner));
        made(creation.send().await.map_err(write_error("create the VPC"))?.vpc.and_then(|vpc| vpc.vpc_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, spec: &&NetworkSpec, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = account.writer(&found.location);
        let additions = spec.prefixes.difference(&found.observed.prefixes).map(async |range| {
            range.addr().is_ipv4().ok_or_else(|| PROVIDER.refuse(range, Refusal::Unsupported("the provider assigns the IPv6 ranges of a VPC")))?;
            let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).cidr_block(range.to_string());
            addition.send().await.map(drop).map_err(write_error("add an address range to the VPC"))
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
        let mut associations = native.ipv6_cidr_block_association_set().iter().filter_map(|held| held.ipv6_cidr_block_state()?.state());
        let is_ready = native.state() == Some(&SubnetState::Available) && !associations.any(|code| *code == SubnetCidrBlockStateCode::Associating);
        let failure = native.state().filter(|state| matches!(state, SubnetState::Failed | SubnetState::FailedInsufficientCapacity)).map(|state| state.as_str().to_owned());
        let zones = [native.availability_zone_id(), native.availability_zone()];
        let zone = account.zone(zones);
        let subnet = Self {
            network: native.vpc_id().ok_or_else(|| missing(native.subnet_id().unwrap_or("a subnet")))?.to_owned(),
            prefixes: prefixes(held_ranges(&native))?,
            location: zones.into_iter().flatten().find(|name| zone.as_deref() != Some(*name)).map(str::to_owned),
            default: false,
        };
        Ok(Observation { location: Location { region: Some(native.region.clone()), zone }, failure, ..native.observation(is_ready, subnet)? })
    }

    async fn create(account: &Account, Segment { network, prefix, location }: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let region = account.region()?;
        let zone = location.or(account.location().zone.as_deref()).filter(|zone| *zone != region).map(str::to_owned);
        let (name, id) = if zone.as_deref().is_some_and(|zone| zone.starts_with(region)) { (zone, None) } else { (None, zone) };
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

    async fn observe(_: &Account, native: Regional<VpcPeeringConnection>) -> Result<Observation<Self>, ProviderError> {
        let id = native.vpc_peering_connection_id().unwrap_or("a VPC peering");
        let [requester, accepter] = [native.requester_vpc_info(), native.accepter_vpc_info()].map(|end| end.and_then(|end| end.vpc_id.clone()).ok_or_else(|| missing(id)));
        let state = match code(&native) {
            Some(PeeringCode::Active | PeeringCode::Provisioning) => State::Active,
            Some(PeeringCode::Deleting) => State::Deleting,
            _ => State::Pending,
        };
        native.observation(code(&native) == Some(&PeeringCode::Active), Self { network: requester?, remote: accepter?, state })
    }

    async fn recover(account: &Account, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let ends = ["requester-vpc-info.vpc-id", "accepter-vpc-info.vpc-id"].map(|end| Filter::builder().name(end).values(wanted.network).values(wanted.remote).build());
        let natives = VpcPeeringConnection::list(&Client::new(account.config()), Some(ends.into())).try_collect::<Vec<_>>().await?;
        let is_visible = |native: &VpcPeeringConnection| !wanted.accepts || code(native) != Some(&PeeringCode::InitiatingRequest);
        let Some(native) = PROVIDER.unique(owner, natives)?.filter(is_visible) else { return Ok(None) };
        let found = Self::observe(account, Regional { region: account.region()?.to_owned(), native }).await?;
        let asked = (wanted.accepts && found.observed.state == State::Pending).then_some(Owner::Request(owner));
        let observed = Self { network: wanted.network.to_owned(), remote: wanted.remote.to_owned(), ..found.observed };
        Ok(Some(Observation { owner: found.owner.or(asked), observed, ..found }))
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

fn code(native: &VpcPeeringConnection) -> Option<&PeeringCode> { native.status()?.code() }
