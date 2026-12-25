use core::future::ready;
use core::net::IpAddr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::ProvideErrorMetadata;
use aws_sdk_ec2::types::{
    self, AttributeBooleanValue, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, VpcCidrBlockStateCode, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode as PeeringCode, VpcState,
};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native, Regional, filter, made, owner_tags};
use zirbana_accounts::{Identity, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Networks, Reach, each, looped, untranslatable};
use crate::resources::{Connection, INTERNET, NatGateway, Network, Occupant, Peering, Segment, State, Subnet, TimeoutSeconds, overlap};
use crate::topology::{NatSpec, NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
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
        fault.or(misfit).or_else(|| looped(PROVIDER, spec)).or_else(|| untranslatable(PROVIDER, spec, |_, nat| gateway_fault(spec, nat))).map_or(Ok(()), Err)
    }

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { Some(self) }

    fn routes_peerings(&self) -> bool { true }

    fn assigns_ipv6(&self) -> bool { true }

    fn admits(&self) -> Reach { Reach::Network }

    async fn occupants(&self, _: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError> {
        let interfaces = types::NetworkInterface::list(&Client::new(self.config()), Some(vec![filter("subnet-id", subnet)]));
        let occupants = interfaces.and_then(async |held| {
            let id = held.network_interface_id().ok_or_else(|| missing("a network interface"))?;
            let machine = held.attachment().and_then(|attached| attached.instance_id());
            Ok(match (machine, held.description().filter(|text| !text.is_empty())) {
                (Some(machine), _) => Occupant::Machine(Identity { id: machine.to_owned(), immutable: machine.to_owned() }),
                (None, Some(text)) if let Some(gateway) = text.strip_prefix("Interface for NAT Gateway ") => Occupant::NatGateway(gateway.to_owned()),
                (None, Some(text)) => Occupant::Other(format!("{id} ({text})")),
                (None, None) => Occupant::Other(id.to_owned()),
            })
        });
        occupants.try_collect().await
    }
}

fn gateway_fault(spec: &NetworkSpec, nat: &NatSpec) -> Option<Refusal> {
    let leads_out = |uplink: &IpNet| spec.subnets.get(uplink).is_some_and(|held| held.nat.is_none() && !matches!(held.routes.get(&INTERNET[0]), Some(Some(_))));
    let faults = [
        (nat.size.is_some() || nat.timeouts != TimeoutSeconds::default()).then_some(Refusal::Unsupported("the provider scales a NAT gateway and ends its idle connections by its own rules")),
        (!nat.uplink.as_ref().is_some_and(leads_out)).then_some(Refusal::Invalid("a NAT gateway needs another subnet as its uplink, which leads to the internet by itself")),
        (spec.source == Source::Create && spec.ingress.is_none()).then_some(Refusal::Invalid("a NAT gateway needs an internet gateway, which a new network gets with any `ingress`")),
    ];
    faults.into_iter().flatten().next()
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
        let creation = account.writer(account.location()).create_vpc().set_cidr_block(primary).set_amazon_provided_ipv6_cidr_block(spec.ipv6.then_some(true));
        let creation = creation.tag_specifications(owner_tags(ResourceType::Vpc, owner));
        made(creation.send().await.map_err(write_error("create the VPC"))?.vpc.and_then(|vpc| vpc.vpc_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, spec: &&NetworkSpec, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = account.writer(&found.location);
        let held = &found.observed.prefixes;
        let is_unassigned = spec.ipv6 && !held.iter().any(|range| range.addr().is_ipv6());
        let additions = spec.prefixes.difference(held).map(Some).chain(is_unassigned.then_some(None)).map(async |range| {
            let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).set_cidr_block(range.map(ToString::to_string));
            addition.set_amazon_provided_ipv6_cidr_block(range.is_none().then_some(true)).send().await.map(drop).map_err(write_error("add an address range to the VPC"))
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
        let is_assigning = native.cidr_block().is_none() || native.assign_ipv6_address_on_creation() == Some(true);
        let zones = [native.availability_zone_id(), native.availability_zone()];
        let zone = account.zone(zones);
        let subnet = Self {
            network: native.vpc_id().ok_or_else(|| missing(native.subnet_id().unwrap_or("a subnet")))?.to_owned(),
            prefixes: prefixes(held_ranges(&native).filter(|range| is_assigning || Some(*range) == native.cidr_block()))?,
            location: zones.into_iter().flatten().find(|name| zone.as_deref() != Some(*name)).map(str::to_owned),
            default: false,
        };
        Ok(Observation { location: Location { region: Some(native.region.clone()), zone }, failure, ..native.observation(is_ready, subnet)? })
    }

    async fn create(account: &Account, Segment { network, prefix, location, .. }: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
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

    async fn apply(account: &Account, found: &Observation<Self>, wanted: &Segment<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (&found.identity.id, account.writer(&found.location));
        let beside = types::Subnet::list(&Client::new(&account.at(&found.location)), Some(vec![filter("vpc-id", wanted.network)])).try_collect::<Vec<_>>().await?;
        let is_ranged = beside.iter().filter(|subnet| subnet.subnet_id() == Some(id.as_str())).any(|subnet| held_ranges(subnet).any(|range| Some(range) != subnet.cidr_block()));
        if is_ranged {
            let assigned = AttributeBooleanValue::builder().value(true).build();
            let assignment = client.modify_subnet_attribute().subnet_id(id).assign_ipv6_address_on_creation(assigned);
            return assignment.send().await.map(|_| None).map_err(write_error("assign IPv6 addresses in the subnet"));
        }
        let network = Supplier::<Network>::find(account, Lookup::Id(wanted.network)).await?.ok_or_else(|| missing(wanted.network))?;
        let range = free_range(&network.observed, wanted.prefix, &prefixes(beside.iter().flat_map(held_ranges))?);
        let range = range.ok_or_else(|| PROVIDER.refuse(id, Refusal::State("its network has no free IPv6 range for a subnet")))?;
        match client.associate_subnet_cidr_block().subnet_id(id).ipv6_cidr_block(range.to_string()).send().await {
            Err(refused) if refused.code() == Some("InvalidSubnet.Conflict") => Ok(None),
            answer => answer.map(|_| None).map_err(write_error("add an IPv6 range to the subnet")),
        }
    }
}

fn free_range(network: &Network, beside: IpNet, taken: &BTreeSet<IpNet>) -> Option<IpNet> {
    let assigned = network.prefixes.iter().find_map(|range| if let IpNet::V6(range) = range { range.subnets(64).ok() } else { None })?.map(IpNet::V6).collect_vec();
    let place = match beside {
        IpNet::V4(range) => u32::from(range.network()).checked_shr((range.max_prefix_len() - range.prefix_len()).into()).map_or(0, |place| place.to_be_bytes()[3]),
        IpNet::V6(_) => 0,
    };
    let is_free = |range: &&IpNet| !taken.iter().any(|held| overlap(held, range));
    assigned.iter().cycle().skip(place.into()).take(assigned.len()).find(is_free).copied()
}

// --- [PEERINGS]

#[async_trait]
impl Kind<Account> for Peering {
    type Native = Regional<VpcPeeringConnection>;

    const ENDPOINT: &'static str = "vpc-peering-connection-id";
    const REPLAY: Replay = Replay::Mark;

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Regional<VpcPeeringConnection>, ProviderError>> {
        let peerings = Natives::<Regional<VpcPeeringConnection>>::rows(account, <Self as Kind<Account>>::ENDPOINT, lookup);
        peerings.try_filter(|native| ready(code(native) != Some(&PeeringCode::Failed))).boxed()
    }

    async fn observe(_: &Account, native: Regional<VpcPeeringConnection>) -> Result<Observation<Self>, ProviderError> {
        let id = native.vpc_peering_connection_id().unwrap_or("a VPC peering");
        let [requester, accepter] = [native.requester_vpc_info(), native.accepter_vpc_info()].map(|end| end.and_then(|end| end.vpc_id.clone()).ok_or_else(|| missing(id)));
        let state = match code(&native) {
            Some(PeeringCode::Active | PeeringCode::Provisioning) => State::Active,
            Some(PeeringCode::Deleting | PeeringCode::Failed) => State::Deleting,
            _ => State::Pending,
        };
        let failed = native.status().filter(|status| status.code() == Some(&PeeringCode::Failed));
        let failure = failed.map(|status| status.message().unwrap_or(PeeringCode::Failed.as_str()).to_owned());
        Ok(Observation { failure, ..native.observation(code(&native) == Some(&PeeringCode::Active), Self { network: requester?, remote: accepter?, state })? })
    }

    async fn recover(account: &Account, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let ends = ["requester-vpc-info.vpc-id", "accepter-vpc-info.vpc-id"].map(|end| Filter::builder().name(end).values(wanted.network).values(wanted.remote).build());
        let natives = VpcPeeringConnection::list(&Client::new(account.config()), Some(ends.into())).try_collect::<Vec<_>>().await?;
        let is_visible = |native: &VpcPeeringConnection| !wanted.accepts || code(native) != Some(&PeeringCode::InitiatingRequest);
        let (failed, live) = natives.into_iter().partition::<Vec<_>, _>(|native| code(native) == Some(&PeeringCode::Failed));
        let refused = failed.into_iter().find(|native| ec2::owner(native.tags()) == Some(Owner::Request(owner)));
        let Some(native) = PROVIDER.unique(owner, live)?.or(refused).filter(is_visible) else { return Ok(None) };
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
