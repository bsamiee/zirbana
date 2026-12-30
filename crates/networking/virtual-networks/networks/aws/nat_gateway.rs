use core::{future::ready, net::Ipv4Addr};
use std::{collections::BTreeSet, io::ErrorKind};

use async_trait::async_trait;
use aws_sdk_ec2::types::{self, Address, AvailabilityMode, AvailabilityZoneAddress, DomainType, Filter, NatGatewayState, ResourceType, TagSpecification};
use aws_sdk_ec2::{Client, primitives::DateTime};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{self, Native, filter, made, owner_tags, tag};
use zirbana_accounts::aws::{Account, AvailabilityZone, write_error};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Location, Lookup, MutationBatch, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Resource, Scope, Submission, Supplier, SyncStatus, present,
};

use super::{PROVIDER, missing};
use crate::resources::{NatGateway, NatGatewayCapabilities, NatGatewayRequest, Placement, State, TimeoutSeconds};

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: (&str, &str) = ("reserved-for", "nat-gateway");

// --- [TYPES] ---------------------------------------------------------------------------

enum Availability<'input> {
    Zonal { subnet: &'input str },
    Regional { network: &'input str, zone: AvailabilityZone<String> },
}

impl<'input> Availability<'input> {
    fn new(account: &Account, request: &NatGatewayRequest<'input>) -> Result<Self, ProviderError> {
        match (request.uplink, request.zone) {
            (Some(subnet), _) => Ok(Self::Zonal { subnet }),
            (None, Some(zone)) => Ok(Self::Regional { network: request.network, zone: account.zone_reference(Some(zone)) }),
            (None, None) => Err(PROVIDER.refuse(request.subnet, Refusal::Invalid("a NAT gateway for it needs the Availability Zone of the subnet"))),
        }
    }

    const fn place(&self) -> &'input str {
        match self {
            Self::Zonal { subnet } => subnet,
            Self::Regional { network, .. } => network,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the Elastic IP {allocation} reserved for the NAT gateway stays in the account, which pays for it until the gateway is made or removed")]
struct RetainedAddress {
    allocation: String,
    source: ProviderError,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<NatGateway> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None } }

    fn capabilities(&self) -> NatGatewayCapabilities { NatGatewayCapabilities { takes_uplink: true, ..NatGatewayCapabilities::default() } }

    fn list(&self) -> Discovery<'_, NatGateway> { gateways(self).try_filter(|found| ready(NatGateway::removal(found) != SyncStatus::Synced)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<NatGateway>>, ProviderError> { lookup.select(PROVIDER, gateways(self)).await }

    async fn create(&self, wanted: NatGatewayRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let availability = Availability::new(self, &wanted)?;
        if !wanted.addresses.is_empty() {
            let allocations = allocation_ids(self, wanted.addresses).await?;
            let former = allocations.join(" ");
            return create_gateway(self, self.location(), availability, allocations, (owner, &former)).await;
        }
        let (key, purpose) = RESERVED;
        let marks = TagSpecification::builder().resource_type(ResourceType::ElasticIp).tags(tag(Owner::KEY, owner)).tags(tag(key, purpose)).build();
        let reservation = self.writer(self.location()).allocate_address().domain(DomainType::Vpc).tag_specifications(marks);
        let reserved = reservation.send().await.map_err(write_error("reserve the Elastic IP of the NAT gateway"))?.allocation_id;
        let allocation = reserved.ok_or_else(|| missing(format_args!("the Elastic IP reserved for {owner}")).unconfirmed())?;
        match create_gateway(self, self.location(), availability, vec![allocation.clone()], (owner, &allocation)).await {
            Err(refused) if refused.is_rejected() && refused.kind() != ErrorKind::ResourceBusy => Err(match release(self, self.location(), Some(allocation.clone())).await {
                Ok(_) => refused,
                Err(_) => retained(&allocation, refused).unconfirmed(),
            }),
            sent => sent.map_err(ProviderError::unconfirmed),
        }
    }

    async fn mark(&self, found: &Observation<NatGateway>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let marked = [Some(&found.identity.id), found.revision.as_ref()].into_iter().flatten().unique().cloned().collect();
        let marking = self.writer(&found.location).create_tags().set_resources(Some(marked)).tags(tag(Owner::KEY, owner));
        marking.send().await.map(|_| None).map_err(write_error("tag the NAT gateway and its Elastic IP with their owner"))
    }

    async fn apply(&self, found: &Observation<NatGateway>, wanted: &NatGatewayRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match (found.observed.state, &found.revision, found.owning_request()) {
            (State::Stale, Some(reserved), Some(owner)) if wanted.addresses.is_empty() => {
                let availability = Availability::new(self, wanted)?;
                let sent = create_gateway(self, &found.location, availability, vec![reserved.clone()], (owner, &found.identity.id)).await;
                sent.map(|_| None).map_err(|error| retained(reserved, error))
            }
            (State::Stale, reserved, _) => release(self, &found.location, reserved.clone()).await,
            _ => Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("the provider has neither sizes nor timeouts for a NAT gateway"))),
        }
    }

    async fn delete(&self, found: &Observation<NatGateway>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let deletion = async { present(types::NatGateway::delete(self.writer(&found.location), id.clone()).await).map(|_| None) };
        let released = async {
            let left = Supplier::<NatGateway>::find(self, Lookup::Id(id)).await?;
            release(self, &found.location, left.filter(|left| left.observed.state == State::Stale).and_then(|left| left.revision)).await
        };
        let sent = MutationBatch::default().then((found.observed.state != State::Stale).then_some(deletion)).await?;
        sent.then([released]).await.map(|sent| sent.operation)
    }
}

fn gateways(account: &Account) -> Discovery<'_, NatGateway> {
    account.discover(|config| {
        let read = async move {
            let (client, (key, purpose)) = (Client::new(&config), RESERVED);
            let reserved = Address::list(&client, Some(vec![filter(&format!("tag:{key}"), purpose)])).try_collect::<Vec<_>>().await?;
            let natives = types::NatGateway::list(&client, None).try_collect::<Vec<_>>().await?;
            let last = |address: &Address| natives.iter().filter(|native| holds(native, address)).max_by_key(|native| (!is_ended(native), native.create_time().map(DateTime::secs)));
            let held = reserved.iter().map(|address| last(address).map_or_else(|| observed(address, None, Some(address)), |native| observed(native, Some(native), Some(address))));
            let is_other = |native: &&types::NatGateway| native.state() != Some(&NatGatewayState::Deleted) && !reserved.iter().any(|address| holds(native, address));
            let others = natives.iter().filter(is_other).map(|native| observed(native, Some(native), None));
            Ok::<_, ProviderError>(stream::iter(held.chain(others).collect_vec()))
        };
        stream::once(read).try_flatten().boxed()
    })
}

fn holds(native: &types::NatGateway, address: &Address) -> bool { native.nat_gateway_addresses().iter().filter_map(|held| held.allocation_id()).any(|held| Some(held) == address.allocation_id()) }

fn is_ended(native: &types::NatGateway) -> bool { matches!(native.state(), Some(NatGatewayState::Deleted | NatGatewayState::Failed)) }

fn observed(named: &impl Native, native: Option<&types::NatGateway>, reserved: Option<&Address>) -> Result<Observation<NatGateway>, ProviderError> {
    let state = match (native.and_then(|native| native.state()), reserved) {
        (Some(NatGatewayState::Available), _) => State::Active,
        (Some(NatGatewayState::Deleted | NatGatewayState::Failed), Some(_)) => State::Stale,
        (Some(NatGatewayState::Deleted | NatGatewayState::Deleting | NatGatewayState::Failed), _) => State::Deleting,
        (None, Some(address)) if address.association_id().is_none_or(str::is_empty) => State::Stale,
        _ => State::Pending,
    };
    let failed = native.filter(|native| native.state() == Some(&NatGatewayState::Failed));
    let allocation = reserved.and_then(|address| address.allocation_id());
    let failure = failed.map(|failed| {
        let reason = failed.failure_message().or(failed.failure_code()).unwrap_or(NatGatewayState::Failed.as_str());
        allocation.map_or_else(|| reason.to_owned(), |allocation| format!("{reason}. The Elastic IP {allocation} stays reserved for it"))
    });
    let placement = native.and_then(|native| native.vpc_id()).map(|network| Placement { network: network.to_owned(), subnet: None, default_gateway: false });
    let addresses = native.into_iter().flat_map(types::NatGateway::nat_gateway_addresses).filter_map(|held| held.public_ip());
    let addresses = addresses.map(str::parse).collect::<Result<BTreeSet<Ipv4Addr>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the addresses of the NAT gateway"))?;
    let uplink = native.and_then(|native| native.subnet_id()).map(str::to_owned);
    let gateway = NatGateway { state, size: None, placements: placement.into_iter().collect(), uplink, addresses, timeouts: TimeoutSeconds::default() };
    Ok(Observation { failure, revision: allocation.map(str::to_owned), ..ec2::observation(named, state == State::Active, gateway)? })
}

fn retained(allocation: &str, error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Unconfirmed(_) => error,
        source => ProviderError::sdk(PROVIDER, "create the NAT gateway")(RetainedAddress { allocation: allocation.to_owned(), source }),
    }
}

async fn create_gateway(account: &Account, location: &Location, availability: Availability<'_>, allocations: Vec<String>, (owner, former): (Uuid, &str)) -> Result<Submission, ProviderError> {
    let token = Uuid::new_v5(&owner, format!("{former} {}", availability.place()).as_bytes());
    let creation = account.writer(location).create_nat_gateway().client_token(token).tag_specifications(owner_tags(ResourceType::Natgateway, owner));
    let creation = match availability {
        Availability::Zonal { subnet } => {
            let mut allocations = allocations.into_iter();
            let creation = creation.availability_mode(AvailabilityMode::Zonal).subnet_id(subnet).set_allocation_id(allocations.next());
            creation.set_secondary_allocation_ids(Some(allocations.collect::<Vec<_>>()).filter(|others| !others.is_empty()))
        }
        Availability::Regional { network, zone: AvailabilityZone { id, name } } => {
            let address = AvailabilityZoneAddress::builder().set_availability_zone(name).set_availability_zone_id(id).set_allocation_ids(Some(allocations)).build();
            creation.availability_mode(AvailabilityMode::Regional).vpc_id(network).availability_zone_addresses(address)
        }
    };
    let created = creation.send().await.map_err(write_error("create the NAT gateway"))?;
    made(created.nat_gateway.and_then(|native| native.nat_gateway_id), owner)
}

async fn allocation_ids(account: &Account, addresses: &BTreeSet<Ipv4Addr>) -> Result<Vec<String>, ProviderError> {
    let stated = Filter::builder().name("public-ip").set_values(Some(addresses.iter().map(ToString::to_string).collect())).build();
    let held = Address::list(&Client::new(account.config()), Some(vec![stated])).try_filter_map(|address| ready(Ok(address.allocation_id))).try_collect::<BTreeSet<_>>().await?;
    (held.len() == addresses.len()).ok_or_else(|| PROVIDER.refuse(format_args!("the Elastic IPs {}", addresses.iter().format(", ")), Refusal::Absent))?;
    Ok(held.into_iter().collect())
}

async fn release(account: &Account, location: &Location, reserved: Option<String>) -> Result<Option<Operation>, ProviderError> {
    let releasing = reserved.map(|reserved| Address::delete(account.writer(location), reserved));
    present(OptionFuture::from(releasing).await.transpose()).map(|_| None)
}
