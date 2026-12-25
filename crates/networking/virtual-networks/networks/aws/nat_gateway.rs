use core::future::ready;
use core::net::Ipv4Addr;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::primitives::DateTime;
use aws_sdk_ec2::types::{self, Address, DomainType, Filter, NatGatewayState, ResourceType, TagSpecification};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native, filter, made, owner_tags, tag};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Replay, Resource, Scope, Standing, Submission, Supplier, present};

use super::{PROVIDER, missing};
use crate::networks::each;
use crate::resources::{NatGateway, Placement, State, TimeoutSeconds, Translation};

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: (&str, &str) = ("reserved-for", "nat-gateway");

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<NatGateway> for Account {
    fn list(&self) -> Discovery<'_, NatGateway> { gateways(self).try_filter(|found| ready(NatGateway::removal(found) != Standing::Settled)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<NatGateway>>, ProviderError> { lookup.select(PROVIDER, gateways(self)).await }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, wanted: Translation<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        if !wanted.addresses.is_empty() {
            let allocations = allocations(self, wanted.addresses).await?;
            return translate(self, self.location(), &wanted, allocations, owner).await;
        }
        let (key, purpose) = RESERVED;
        let marks = TagSpecification::builder().resource_type(ResourceType::ElasticIp).tags(tag(Owner::KEY, owner)).tags(tag(key, purpose)).build();
        let reservation = self.writer(self.location()).allocate_address().domain(DomainType::Vpc).tag_specifications(marks);
        let reserved = reservation.send().await.map_err(write_error("reserve the Elastic IP of the NAT gateway"))?.allocation_id;
        let allocation = reserved.ok_or_else(|| missing(format_args!("the Elastic IP reserved for {owner}")).unconfirmed())?;
        translate(self, self.location(), &wanted, vec![allocation], owner).await.map_err(ProviderError::unconfirmed)
    }

    async fn mark(&self, found: &Observation<NatGateway>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let marked = [Some(&found.identity.id), found.revision.as_ref()].into_iter().flatten().unique().cloned().collect();
        let marking = self.writer(&found.location).create_tags().set_resources(Some(marked)).tags(tag(Owner::KEY, owner));
        marking.send().await.map(|_| None).map_err(write_error("tag the NAT gateway and its Elastic IP with their owner"))
    }

    async fn apply(&self, found: &Observation<NatGateway>, wanted: &Translation<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match (found.observed.state, &found.revision, found.owning_request()) {
            (State::Stale, Some(reserved), Some(owner)) if wanted.addresses.is_empty() => translate(self, &found.location, wanted, vec![reserved.clone()], owner).await.map(|_| None),
            (State::Stale, reserved, _) => release(self, &found.location, reserved.as_deref()).await.map(|()| None),
            _ => Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("the provider has neither sizes nor timeouts for a NAT gateway"))),
        }
    }

    async fn delete(&self, found: &Observation<NatGateway>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (&found.identity.id, self.writer(&found.location));
        let deletion = async { present(client.delete_nat_gateway().nat_gateway_id(id).send().await.map_err(write_error("delete the NAT gateway"))).map(drop) };
        let is_begun = each(false, (found.observed.state != State::Stale).then_some(deletion)).await?;
        let left = Supplier::<NatGateway>::find(self, Lookup::Id(id)).await.map_err(|error| if is_begun { error.unconfirmed() } else { error })?;
        let reserved = left.filter(|left| left.observed.state == State::Stale).and_then(|left| left.revision);
        each(is_begun, [release(self, &found.location, reserved.as_deref())]).await.map(|_| None)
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
    let failure = failed.map(|failed| failed.failure_message().or(failed.failure_code()).unwrap_or(NatGatewayState::Failed.as_str()).to_owned());
    let placement = native.and_then(|native| Some(Placement { network: native.vpc_id()?.to_owned(), subnet: native.subnet_id().map(str::to_owned), default_gateway: false }));
    let addresses = native.into_iter().flat_map(types::NatGateway::nat_gateway_addresses).filter_map(|held| held.public_ip());
    let addresses = addresses.map(str::parse).collect::<Result<BTreeSet<Ipv4Addr>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode the addresses of the NAT gateway"))?;
    let gateway = NatGateway { state, size: None, placements: placement.into_iter().collect(), addresses, timeouts: TimeoutSeconds::default() };
    Ok(Observation { failure, revision: reserved.and_then(|address| address.allocation_id.clone()), ..ec2::observation(named, state == State::Active, gateway)? })
}

async fn translate(account: &Account, location: &Location, wanted: &Translation<'_>, allocations: Vec<String>, owner: Uuid) -> Result<Submission, ProviderError> {
    let mut allocations = allocations.into_iter();
    let creation = account.writer(location).create_nat_gateway().subnet_id(wanted.subnet).set_allocation_id(allocations.next());
    let creation = creation.set_secondary_allocation_ids(Some(allocations.collect::<Vec<_>>()).filter(|others| !others.is_empty()));
    let created = creation.tag_specifications(owner_tags(ResourceType::Natgateway, owner)).send().await.map_err(write_error("create the NAT gateway"))?;
    made(created.nat_gateway.and_then(|native| native.nat_gateway_id), owner)
}

async fn allocations(account: &Account, addresses: &BTreeSet<Ipv4Addr>) -> Result<Vec<String>, ProviderError> {
    let stated = Filter::builder().name("public-ip").set_values(Some(addresses.iter().map(ToString::to_string).collect())).build();
    let held = Address::list(&Client::new(account.config()), Some(vec![stated])).try_collect::<Vec<_>>().await?;
    let held = held.into_iter().filter_map(|address| address.allocation_id).collect_vec();
    (held.len() == addresses.len()).ok_or_else(|| PROVIDER.refuse(format_args!("the Elastic IPs {}", addresses.iter().format(", ")), Refusal::Absent))?;
    Ok(held)
}

async fn release(account: &Account, location: &Location, reserved: Option<&str>) -> Result<(), ProviderError> {
    let Some(reserved) = reserved else { return Ok(()) };
    let releasing = account.writer(location).release_address().allocation_id(reserved);
    present(releasing.send().await.map_err(write_error("release the Elastic IP of the NAT gateway"))).map(drop)
}
