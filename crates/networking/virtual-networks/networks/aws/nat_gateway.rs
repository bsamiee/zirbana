use core::{future::ready, net::Ipv4Addr};
use std::{collections::BTreeSet, io::ErrorKind};

use async_trait::async_trait;
use aws_sdk_ec2::types::{self, Address, AvailabilityMode, AvailabilityZoneAddress, DomainType, Filter, NatGatewayState, ResourceType, TagSpecification};
use aws_sdk_ec2::{Client, primitives::DateTime};
use futures::{FutureExt, StreamExt, TryFutureExt, TryStreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{self, Native, filter, made, owner_tags, tag};
use zirbana_accounts::aws::{Account, AvailabilityZone, write_error};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Location, Lookup, Mutations, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Scope, Submission, Supplier, gone,
};

use super::{PROVIDER, missing};
use crate::resources::{Integrity, NatGateway, NatGatewayRequest, Placement, TimeoutSeconds};

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: (&str, &str) = ("reserved-for", "nat-gateway");

// --- [TYPES] ---------------------------------------------------------------------------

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

    fn list(&self) -> Discovery<'_, NatGateway> { gateways(self).try_filter(|found| ready(found.observed.integrity != Integrity::Ended)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<NatGateway>>, ProviderError> { lookup.select(PROVIDER, gateways(self)).await }

    fn check(&self, wanted: &NatGatewayRequest<'_>) -> Result<(), ProviderError> {
        let refusal = match wanted {
            NatGatewayRequest { zone: None, uplink: None, .. } => Refusal::Invalid("it needs the Availability Zone of its subnet"),
            NatGatewayRequest { size: None, timeouts: TimeoutSeconds { tcp: None, udp: None, icmp: None }, .. } => return Ok(()),
            NatGatewayRequest { .. } => Refusal::Unsupported("the provider scales it and ends its idle connections by its own rules"),
        };
        Err(PROVIDER.refuse("the NAT gateway", refusal))
    }

    async fn create(&self, wanted: NatGatewayRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        if !wanted.addresses.is_empty() {
            let allocations = allocation_ids(self, wanted.addresses).await?;
            return create_gateway(self, self.location(), &wanted, allocations, owner, None).await;
        }
        let (key, purpose) = RESERVED;
        let marks = TagSpecification::builder().resource_type(ResourceType::ElasticIp).tags(tag(Owner::KEY, owner)).tags(tag(key, purpose)).build();
        let reservation = self.writer(self.location()).allocate_address().domain(DomainType::Vpc).tag_specifications(marks);
        let reserved = reservation.send().await.map_err(write_error)?.allocation_id;
        let allocation = reserved.ok_or_else(|| missing(format_args!("the Elastic IP reserved for {owner}")).unconfirmed())?;
        match create_gateway(self, self.location(), &wanted, vec![allocation.clone()], owner, Some(&allocation)).await {
            Err(refused) if refused.is_rejected() && refused.kind() != ErrorKind::ResourceBusy => Err(match release(self, self.location(), Some(&allocation)).await {
                Ok(_) => refused,
                Err(_) => retained(&allocation, refused).unconfirmed(),
            }),
            sent => sent.map_err(ProviderError::unconfirmed),
        }
    }

    async fn mark(&self, found: &Observation<NatGateway>, owner: Uuid) -> Result<Operation, ProviderError> {
        let marked = [Some(&found.identity.id), found.revision.as_ref()].into_iter().flatten().unique().cloned().collect();
        let marking = self.writer(&found.location).create_tags().set_resources(Some(marked)).tags(tag(Owner::KEY, owner));
        marking.send().await.map(|_| Operation::default()).map_err(write_error)
    }

    async fn apply(&self, found: &Observation<NatGateway>, wanted: &NatGatewayRequest<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        match (found.observed.integrity, &found.revision, found.owning_request()) {
            (Integrity::Stale, Some(reserved), Some(owner)) if wanted.addresses.is_empty() => {
                Supplier::<NatGateway>::check(self, wanted)?;
                let sent = create_gateway(self, &found.location, wanted, vec![reserved.clone()], owner, Some(&found.identity.id)).await;
                sent.map(Operation::from).map_err(|error| retained(reserved, error))
            }
            (Integrity::Stale, reserved, _) => release(self, &found.location, reserved.as_deref()).await,
            _ => Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("the provider has neither sizes nor timeouts for a NAT gateway"))),
        }
    }

    async fn delete(&self, found: &Observation<NatGateway>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &found.identity.id;
        let deletion = types::NatGateway::delete(self.writer(&found.location), id.clone()).map_ok(Operation::from).map(gone);
        let released = async {
            let left = Supplier::<NatGateway>::find(self, Lookup::Id(id)).await?;
            release(self, &found.location, left.filter(|left| left.observed.integrity == Integrity::Stale).and_then(|left| left.revision).as_deref()).await
        };
        Mutations::new().then((found.observed.integrity != Integrity::Stale).then_some(deletion)).then([released]).await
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
    let allocation = reserved.and_then(|address| address.allocation_id());
    let integrity = match (native, reserved) {
        (Some(native), None) if is_ended(native) => Integrity::Ended,
        (Some(native), Some(_)) if is_ended(native) => Integrity::Stale,
        (None, Some(address)) if address.association_id().is_none_or(str::is_empty) => Integrity::Stale,
        _ => Integrity::Intact,
    };
    let condition = match native.and_then(|native| Some((native, native.state()?))) {
        Some((_, NatGatewayState::Available)) => Condition::Ready,
        Some((_, NatGatewayState::Deleting)) => Condition::Leaving,
        Some((failed, state @ NatGatewayState::Failed)) => {
            let reason = failed.failure_message().or(failed.failure_code()).unwrap_or(state.as_str());
            Condition::Failed(allocation.map_or_else(|| reason.to_owned(), |allocation| format!("{reason}. The Elastic IP {allocation} stays reserved for it")))
        }
        Some(_) | None => Condition::Pending,
    };
    let placement = native.and_then(|native| native.vpc_id()).map(|network| Placement { network: network.to_owned(), subnet: None, default_gateway: false });
    let addresses = native.into_iter().flat_map(types::NatGateway::nat_gateway_addresses).filter_map(|held| held.public_ip());
    let addresses = addresses.map(str::parse).collect::<Result<BTreeSet<Ipv4Addr>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the addresses of the NAT gateway"))?;
    let uplink = native.and_then(|native| native.subnet_id()).map(str::to_owned);
    let gateway = NatGateway { integrity, size: None, placements: placement.into_iter().collect(), uplink, addresses, timeouts: TimeoutSeconds::default() };
    Ok(Observation { revision: allocation.map(str::to_owned), ..ec2::observation(named, condition, gateway)? })
}

fn retained(allocation: &str, error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Unconfirmed(_) => error,
        source => ProviderError::sdk(PROVIDER, "create the NAT gateway")(RetainedAddress { allocation: allocation.to_owned(), source }),
    }
}

async fn create_gateway(account: &Account, location: &Location, wanted: &NatGatewayRequest<'_>, allocations: Vec<String>, owner: Uuid, former: Option<&str>) -> Result<Submission, ProviderError> {
    let token = former.map(|former| Uuid::new_v5(&owner, format!("{former} {}", wanted.uplink.unwrap_or(wanted.network)).as_bytes()).to_string());
    let creation = account.writer(location).create_nat_gateway().set_client_token(token).tag_specifications(owner_tags(ResourceType::Natgateway, owner));
    let creation = match wanted.uplink {
        Some(subnet) => {
            let mut allocations = allocations.into_iter();
            let creation = creation.availability_mode(AvailabilityMode::Zonal).subnet_id(subnet).set_allocation_id(allocations.next());
            creation.set_secondary_allocation_ids(Some(allocations.collect::<Vec<_>>()).filter(|others| !others.is_empty()))
        }
        None => {
            let AvailabilityZone { id, name } = account.zone_reference(wanted.zone);
            let address = AvailabilityZoneAddress::builder().set_availability_zone(name).set_availability_zone_id(id).set_allocation_ids(Some(allocations)).build();
            creation.availability_mode(AvailabilityMode::Regional).vpc_id(wanted.network).availability_zone_addresses(address)
        }
    };
    let created = creation.send().await.map_err(write_error)?;
    made(created.nat_gateway.and_then(|native| native.nat_gateway_id), owner)
}

async fn allocation_ids(account: &Account, addresses: &BTreeSet<Ipv4Addr>) -> Result<Vec<String>, ProviderError> {
    let stated = Filter::builder().name("public-ip").set_values(Some(addresses.iter().map(ToString::to_string).collect())).build();
    let held = Address::list(&Client::new(account.config()), Some(vec![stated])).try_filter_map(|address| ready(Ok(address.allocation_id))).try_collect::<BTreeSet<_>>().await?;
    (held.len() == addresses.len()).ok_or_else(|| PROVIDER.refuse(format_args!("the Elastic IPs {}", addresses.iter().format(", ")), Refusal::Absent))?;
    Ok(held.into_iter().collect())
}

async fn release(account: &Account, location: &Location, reserved: Option<&str>) -> Result<Operation, ProviderError> {
    Mutations::new().then(reserved.map(|reserved| Address::delete(account.writer(location), reserved.to_owned()).map_ok(Operation::from).map(gone))).await
}
