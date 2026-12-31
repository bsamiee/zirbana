use core::{future::ready, net::IpAddr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::types::{
    self, AttributeBooleanValue, AvailabilityZoneState, Filter, ResourceType, SubnetCidrBlockStateCode, SubnetState, VpcCidrBlockStateCode, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode,
    VpcState,
};
use aws_sdk_ec2::{Client, error::ProvideErrorMetadata};
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream::BoxStream};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{self, Native, Regional, filter, made, owner_tags};
use zirbana_accounts::aws::{Account, AvailabilityZone, read_error, write_error};
use zirbana_accounts::{
    Condition, Guarantees, Idempotency, Identity, Kind, Lookup, Mutations, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier,
};

use super::Networks;
use crate::resources::{ExplicitRoutes, Integrity, Ipv6Access, Ipv6Ranges, Network, NetworkCapabilities, Occupant, Peering, PeeringRequest, Reach, Subnet, SubnetCapabilities, SubnetRequest, overlap};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Account {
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

    async fn check_gateway_zone(&self, zone: Option<&str>) -> Result<(), ProviderError> {
        let AvailabilityZone { id, name } = self.zone_reference(zone.or(self.location().zone.as_deref()));
        let answer = Client::new(self.config()).describe_availability_zones().send().await.map_err(read_error)?;
        let zones = |state: AvailabilityZoneState| answer.availability_zones().iter().filter(move |zone| zone.state() == Some(&state));
        let is_wanted = |zone: &&types::AvailabilityZone| id.is_some() && zone.zone_id() == id.as_deref() || name.is_some() && zone.zone_name() == name.as_deref();
        let refused = zones(AvailabilityZoneState::Constrained).find(is_wanted).and_then(types::AvailabilityZone::zone_name).map(|zone| {
            let open = zones(AvailabilityZoneState::Available).filter_map(types::AvailabilityZone::zone_name).sorted().join(", ");
            PROVIDER.refuse(format_args!("a NAT gateway in {zone} (zones that have one: {open})"), Refusal::Unsupported("the zone is constrained. Name a subnet in another one as its uplink"))
        });
        refused.map_or(Ok(()), Err)
    }
}

fn is_block(range: &IpNet) -> bool {
    let is_sized = match range {
        IpNet::V4(_) => (16..=28).contains(&range.prefix_len()),
        IpNet::V6(_) => (44..=64).contains(&range.prefix_len()) && range.prefix_len().is_multiple_of(4),
    };
    is_sized && *range == range.trunc()
}

fn exclusive_block(range: &IpNet) -> Option<u8> {
    match range.addr() {
        IpAddr::V4(address) if address.is_private() || matches!(address.octets(), [198, 19, ..]) => Some(address.octets()[0]),
        _ => None,
    }
}

fn primary(ranges: &BTreeSet<IpNet>) -> Option<&IpNet> { ranges.iter().min_by_key(|range| exclusive_block(range).is_none()) }

fn is_unassigned(range: &IpNet) -> bool { matches!(range.addr(), IpAddr::V4(address) if matches!(address.octets(), [0 | 127 | 224..=239, ..] | [169, 254, ..])) }

fn is_never_added(range: &IpNet) -> bool { matches!(range.addr(), IpAddr::V4(address) if matches!(address.octets(), [10, 0, ..] | [172, 31, ..])) }

fn held_ranges(subnet: &types::Subnet) -> impl Iterator<Item = IpNet> {
    let held = subnet.ipv6_cidr_block_association_set().iter().filter(|held| {
        let code = held.ipv6_cidr_block_state().and_then(|state| state.state());
        matches!(code, Some(SubnetCidrBlockStateCode::Associated | SubnetCidrBlockStateCode::Associating))
    });
    subnet.cidr_block().into_iter().chain(held.filter_map(|held| held.ipv6_cidr_block())).filter_map(|range| range.parse().ok())
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

// --- [NETWORKS]

#[async_trait]
impl Kind<Account> for Network {
    type Native = Regional<types::Vpc>;

    const ENDPOINT: &'static str = "vpc-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn capabilities() -> NetworkCapabilities { NetworkCapabilities { ipv6: Some(Ipv6Ranges::External), explicit_routes: ExplicitRoutes::All, admits: Reach::Network, .. } }

    fn check(_: &Account, spec: &&NetworkSpec) -> Result<(), ProviderError> {
        let ranges = &spec.prefixes;
        let refusal = match spec.source {
            Source::Create if ranges.is_empty() || ranges.iter().any(|range| range.addr().is_ipv6()) => Refusal::Unsupported("a VPC is made of IPv4 ranges alone"),
            Source::Create if !ranges.iter().all(is_block) => Refusal::Invalid("a VPC range is a /16 to a /28 and starts at its first address"),
            Source::Create if ranges.iter().any(is_unassigned) => Refusal::Unsupported("no VPC has a range of 0/8, 127/8, 169.254/16 or 224/4"),
            Source::Create if !ranges.iter().filter_map(exclusive_block).all_equal() => Refusal::Unsupported("a VPC holds ranges of one block among 10/8, 172.16/12, 192.168/16 and 198.19/16"),
            Source::Create if ranges.iter().filter(|range| Some(*range) != primary(ranges)).any(is_never_added) =>
                Refusal::Unsupported("a VPC takes a second range neither of 10.0/16 nor of 172.31/16"),
            Source::Create if spec.ingress.is_none() && spec.subnets.values().any(|subnet| subnet.nat.is_some()) =>
                Refusal::Invalid("a NAT gateway needs an internet gateway, which a new network gets with any `ingress`"),
            Source::Read(_) | Source::Adopt { .. } | Source::Create => return Ok(()),
        };
        Err(PROVIDER.refuse(format_args!("a VPC of {}", ranges.iter().format(", ")), refusal))
    }

    fn observe(_: &Account, native: Regional<types::Vpc>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let ipv4 = native.cidr_block_association_set().iter().map(|held| (held.cidr_block(), held.cidr_block_state()));
        let ipv6 = native.ipv6_cidr_block_association_set().iter().map(|held| (held.ipv6_cidr_block(), held.ipv6_cidr_block_state()));
        let ranges = ipv4.chain(ipv6).filter_map(|(range, state)| Some((range?.parse::<IpNet>().ok()?, state?.state()?, state?))).collect_vec();
        let associated = ranges.iter().filter(|(_, code, _)| **code == VpcCidrBlockStateCode::Associated).map(|(range, ..)| *range).collect::<BTreeSet<_>>();
        let is_changing = ranges.iter().any(|(_, code, _)| matches!(code, VpcCidrBlockStateCode::Associating | VpcCidrBlockStateCode::Disassociating | VpcCidrBlockStateCode::Failing));
        let failed = ranges.iter().find(|(range, code, _)| **code == VpcCidrBlockStateCode::Failed && !associated.contains(range));
        let failure = failed.map(|(range, code, state)| format!("{range}: {}", state.status_message().unwrap_or(code.as_str())));
        let condition = failure.map_or_else(|| (native.state() == Some(&VpcState::Available) && !is_changing).into(), Condition::Failed);
        native.observation(condition, Self { prefixes: associated, account: native.owner_id().map(str::to_owned), region: Some(native.region.clone()), default: false })
    }

    async fn create(account: &Account, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        let creation = account.writer(account.location()).create_vpc().set_cidr_block(primary(&spec.prefixes).map(ToString::to_string)).set_amazon_provided_ipv6_cidr_block(spec.ipv6.then_some(true));
        let creation = creation.tag_specifications(owner_tags(ResourceType::Vpc, owner));
        made(creation.send().await.map_err(write_error)?.vpc.and_then(|vpc| vpc.vpc_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, spec: &&NetworkSpec, _: Uuid) -> Result<Operation, ProviderError> {
        let client = account.writer(&found.location);
        let held = &found.observed.prefixes;
        let is_unassigned = spec.ipv6 && !held.iter().any(|range| range.addr().is_ipv6());
        let additions = spec.prefixes.difference(held).map(Some).chain(is_unassigned.then_some(None)).map(|range| {
            let addition = client.associate_vpc_cidr_block().vpc_id(&found.identity.id).set_cidr_block(range.map(ToString::to_string));
            addition.set_amazon_provided_ipv6_cidr_block(range.is_none().then_some(true)).send().map_ok(drop).map_err(write_error)
        });
        Mutations::new().then(additions).await
    }
}

#[async_trait]
impl Kind<Account> for Subnet {
    type Native = Regional<types::Subnet>;

    const ENDPOINT: &'static str = "subnet-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn capabilities() -> SubnetCapabilities { SubnetCapabilities { withdraws_ipv6: true } }

    fn check(_: &Account, wanted: &SubnetRequest<'_>) -> Result<(), ProviderError> {
        let shape = Refusal::Invalid("a subnet is a /16 to a /28 that starts at its first address, or an IPv6 /44 to /64 in steps of four");
        is_block(&wanted.prefix).ok_or_else(|| PROVIDER.refuse(wanted.prefix, shape))
    }

    fn observe(_: &Account, native: Regional<types::Subnet>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let mut associations = native.ipv6_cidr_block_association_set().iter().filter_map(|held| held.ipv6_cidr_block_state()?.state());
        let condition = match native.state() {
            Some(state @ (SubnetState::Failed | SubnetState::FailedInsufficientCapacity)) => Condition::Failed(state.as_str().to_owned()),
            state => (state == Some(&SubnetState::Available) && !associations.any(|code| *code == SubnetCidrBlockStateCode::Associating)).into(),
        };
        let subnet = Self {
            network: native.vpc_id().ok_or_else(|| missing(native.subnet_id().unwrap_or("a subnet")))?.to_owned(),
            prefixes: held_ranges(&native).collect(),
            ipv6: (native.cidr_block().is_none() || native.assign_ipv6_address_on_creation() == Some(true)).then_some(Ipv6Access::External),
            location: [native.availability_zone_id(), native.availability_zone()].into_iter().flatten().find(|name| native.zone.as_deref() != Some(*name)).map(str::to_owned),
            default: false,
        };
        native.observation(condition, subnet)
    }

    async fn create(account: &Account, SubnetRequest { network, prefix, location, .. }: SubnetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let region = account.region()?;
        let AvailabilityZone { id, name } = account.zone_reference(location.or(account.location().zone.as_deref()).filter(|zone| *zone != region));
        let creation = account.writer(account.location()).create_subnet().vpc_id(network).set_availability_zone(name).set_availability_zone_id(id);
        let creation = match prefix {
            IpNet::V4(range) => creation.cidr_block(range.to_string()),
            IpNet::V6(range) => creation.ipv6_cidr_block(range.to_string()).ipv6_native(true),
        };
        let created = creation.tag_specifications(owner_tags(ResourceType::Subnet, owner)).send().await.map_err(write_error)?;
        made(created.subnet.and_then(|subnet| subnet.subnet_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, wanted: &SubnetRequest<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, client) = (&found.identity.id, account.writer(&found.location));
        let is_numbered = wanted.ipv6.is_some();
        if !is_numbered || found.observed.prefixes.iter().any(|range| range.addr().is_ipv6()) {
            let assigned = AttributeBooleanValue::builder().value(is_numbered).build();
            let assignment = client.modify_subnet_attribute().subnet_id(id).assign_ipv6_address_on_creation(assigned);
            return assignment.send().await.map(|_| Operation::default()).map_err(write_error);
        }
        let beside = types::Subnet::list(&Client::new(&account.at(&found.location)), Some(vec![filter("vpc-id", wanted.network)])).try_collect::<Vec<_>>().await?;
        let network = Supplier::<Network>::find(account, Lookup::Id(wanted.network)).await?.ok_or_else(|| missing(wanted.network))?;
        for range in free_ranges(&network.observed, wanted.prefix, &beside.iter().flat_map(held_ranges).collect()) {
            match client.associate_subnet_cidr_block().subnet_id(id).ipv6_cidr_block(range.to_string()).send().await {
                Err(refused) if refused.code() == Some("InvalidSubnet.Conflict") => (),
                answer => return answer.map(|_| Operation::default()).map_err(write_error),
            }
        }
        Err(PROVIDER.refuse(id, Refusal::State("its network has no free IPv6 range for a subnet")))
    }
}

fn free_ranges(network: &Network, beside: IpNet, taken: &BTreeSet<IpNet>) -> Vec<IpNet> {
    let assigned = network.prefixes.iter().find_map(|range| if let IpNet::V6(range) = range { range.subnets(64).ok() } else { None });
    let assigned = assigned.into_iter().flatten().map(IpNet::V6).collect_vec();
    let place = match beside {
        IpNet::V4(range) => u32::from(range.network()).checked_shr((range.max_prefix_len() - range.prefix_len()).into()).map_or(0, |place| place.to_be_bytes()[3]),
        IpNet::V6(_) => 0,
    };
    let is_free = |range: &&IpNet| !taken.iter().any(|held| overlap(held, range));
    assigned.iter().cycle().skip(place.into()).take(assigned.len()).filter(is_free).copied().collect()
}

// --- [PEERINGS]

#[async_trait]
impl Kind<Account> for Peering {
    type Native = Regional<VpcPeeringConnection>;

    const ENDPOINT: &'static str = "vpc-peering-connection-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn rows<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Regional<VpcPeeringConnection>, ProviderError>> {
        let peerings = Natives::<Regional<VpcPeeringConnection>>::rows(account, <Self as Kind<Account>>::ENDPOINT, lookup);
        peerings.try_filter(|native| ready(code(native) != Some(&VpcPeeringConnectionStateReasonCode::Failed))).boxed()
    }

    fn observe(_: &Account, native: Regional<VpcPeeringConnection>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let id = native.vpc_peering_connection_id().unwrap_or("a VPC peering");
        let [requester, accepter] = [native.requester_vpc_info(), native.accepter_vpc_info()].map(|end| end.and_then(|end| end.vpc_id.clone()).ok_or_else(|| missing(id)));
        let (condition, integrity) = match code(&native) {
            Some(VpcPeeringConnectionStateReasonCode::Active) => (Condition::Ready, Integrity::Intact),
            Some(VpcPeeringConnectionStateReasonCode::Deleting) => (Condition::Leaving, Integrity::Intact),
            Some(VpcPeeringConnectionStateReasonCode::PendingAcceptance) => (Condition::Pending, Integrity::Stale),
            Some(failed @ VpcPeeringConnectionStateReasonCode::Failed) =>
                (Condition::Failed(native.status().and_then(|status| status.message()).unwrap_or(failed.as_str()).to_owned()), Integrity::Ended),
            _ => (Condition::Pending, Integrity::Intact),
        };
        native.observation(condition, Self { network: requester?, remote: accepter?, integrity })
    }

    async fn find_order(account: &Account, wanted: &PeeringRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let ends = ["requester-vpc-info.vpc-id", "accepter-vpc-info.vpc-id"].map(|end| Filter::builder().name(end).values(wanted.network).values(wanted.remote).build());
        let natives = VpcPeeringConnection::list(&Client::new(account.config()), Some(ends.into())).try_collect::<Vec<_>>().await?;
        let is_visible = |native: &VpcPeeringConnection| !wanted.accepts || code(native) != Some(&VpcPeeringConnectionStateReasonCode::InitiatingRequest);
        let (failed, live) = natives.into_iter().partition::<Vec<_>, _>(|native| code(native) == Some(&VpcPeeringConnectionStateReasonCode::Failed));
        let refused = failed.into_iter().find(|native| ec2::owner(native.tags()) == Some(Owner::Request(owner)));
        let Some(native) = PROVIDER.unique(owner, live)?.or(refused).filter(is_visible) else { return Ok(None) };
        let found = Self::observe(account, account.located(native)?, &())?;
        let is_asked = found.observed.integrity == Integrity::Stale;
        let integrity = if is_asked && !wanted.accepts { Integrity::Intact } else { found.observed.integrity };
        let asked = (is_asked && wanted.accepts).then_some(Owner::Request(owner));
        let observed = Self { network: wanted.network.to_owned(), remote: wanted.remote.to_owned(), integrity };
        Ok(Some(Observation { owner: found.owner.or(asked), observed, ..found }))
    }

    async fn create(account: &Account, PeeringRequest { network, remote, peer, accepts }: PeeringRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        if accepts {
            return Ok(Submission { id: None, operation: Operation::default() });
        }
        let creation = account.writer(account.location()).create_vpc_peering_connection().vpc_id(network).peer_vpc_id(remote);
        let creation = creation.set_peer_region(peer.region.clone()).set_peer_owner_id(peer.account.clone()).tag_specifications(owner_tags(ResourceType::VpcPeeringConnection, owner));
        let created = creation.send().await.map_err(write_error)?;
        made(created.vpc_peering_connection.and_then(|native| native.vpc_peering_connection_id), owner)
    }

    async fn apply(account: &Account, found: &Observation<Self>, _: &PeeringRequest<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let call = account.writer(&found.location).accept_vpc_peering_connection().vpc_peering_connection_id(&found.identity.id);
        call.send().await.map(|_| Operation::default()).map_err(write_error)
    }
}

fn code(native: &VpcPeeringConnection) -> Option<&VpcPeeringConnectionStateReasonCode> { native.status()?.code() }
