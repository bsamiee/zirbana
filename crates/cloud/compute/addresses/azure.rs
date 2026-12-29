use core::{future::ready, iter, net::IpAddr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{DeleteOption, InterfaceAddress, NETWORK_INTERFACES, NetworkInterface, PUBLIC_ADDRESSES, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Discovery, Kind, Lookup, Natives, Observation, Operation, ProviderError, Refusal, STEP_LIMIT, Scope, Submission, Supplier, is_same, observed_with};

use super::{Address, AddressFamily, Change, Request, require_interface};
use crate::disks::{Attachment, Placement};
use crate::machines::azure::{Interfaces, PROVIDER, current};

// --- [VALUES] --------------------------------------------------------------------------

const REPLACED: &str = "replaced-address";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    resource_guid: Option<String>,
    pub ip_address: Option<IpAddr>,
    delete_option: Option<DeleteOption>,
    ip_configuration: Option<Reference>,
    nat_gateway: Option<Reference>,
}

impl PublicIp {
    pub(crate) fn is_deleted(&self) -> bool { self.delete_option == Some(DeleteOption::Delete) }

    fn holders(&self) -> impl Iterator<Item = &str> { [&self.ip_configuration, &self.nat_gateway].into_iter().flatten().filter_map(|holder| holder.id.as_deref()) }

    fn assignments(&self, interfaces: Option<&ResourceIndex<NetworkInterface>>) -> Option<Vec<Attachment>> {
        let assigned = self.holders().map(|holder| match interface_of(holder) {
            None => Some(Attachment { machine: holder.to_owned(), .. }),
            Some(interface) => {
                let machine = interfaces?.properties(interface).and_then(|card| card.virtual_machine.as_ref()?.id.as_deref());
                Some(Attachment { machine: machine.unwrap_or(interface).to_owned(), interface: Some(holder.to_owned()), .. })
            }
        });
        assigned.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Address {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = PUBLIC_ADDRESSES;

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let interfaces = subscription.related(NETWORK_INTERFACES, interface_ids(&native)).await?;
        observed(native, Some(&interfaces))
    }

    fn discover<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            Self::rows(subscription, lookup),
            |addresses| subscription.related::<NetworkInterface>(NETWORK_INTERFACES, addresses.iter().flatten().flat_map(interface_ids).collect()),
            |native, interfaces| ready(observed(native, interfaces.as_deref())),
        )
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let version = match request.family {
            AddressFamily::Ipv4 => version(true),
            AddressFamily::Ipv6(None) => version(false),
            AddressFamily::Ipv6(Some(range)) => return Err(PROVIDER.refuse(range.subnet, Refusal::Unsupported("a public IPv6 address belongs to a region and no subnet"))),
        };
        let body = json!({
            "sku": { "name": "Standard", "tier": "Regional" },
            "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let selection = require_interface(place, PROVIDER)?;
        let interface = interface_of(selection).unwrap_or(selection);
        current(subscription, place.machine).await?;
        let holds = |held: &InterfaceAddress, address: &str| held.public_ip_address.as_ref().and_then(|held| held.id.as_deref()).is_some_and(|held| is_same(PROVIDER, held, address));
        let bundled = bundled(subscription, place, interface, selection, found.observed.ip).await?;
        let bundled = bundled.filter(|bundled| !is_same(PROVIDER, &bundled.identity.id, id));
        let edited = |native: &mut Resource<NetworkInterface>| -> Result<(), ProviderError> {
            let card = native.properties.as_mut().ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
            let machine = card.virtual_machine.as_ref().and_then(|machine| machine.id.as_deref());
            machine.is_some_and(|held| is_same(PROVIDER, held, &place.machine.identity.id)).ok_or_else(|| PROVIDER.refuse(interface, Refusal::Replaced))?;
            match change {
                Change::Assign(_) | Change::Move { .. } => {
                    let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                    let configuration = configuration(card, selection, ip).ok_or_else(|| PROVIDER.refuse(selection, "select one IP configuration of the address's family"))?;
                    let is_free = configuration.public_ip_address.is_none() || iter::once(id).chain(bundled.iter().map(|bundled| &bundled.identity.id)).any(|address| holds(configuration, address));
                    is_free.ok_or_else(|| PROVIDER.refuse(selection, Refusal::State("another address is assigned there. Unassign it first")))?;
                    configuration.public_ip_address = Some(Reference { id: Some(id.clone()), ..Reference::default() });
                    native.tags.get_or_insert_default().extend(bundled.iter().map(|bundled| (REPLACED.to_owned(), bundled.identity.id.clone())));
                }
                Change::Unassign(_) => card.ip_configurations.iter_mut().filter_map(|held| held.properties.as_mut()).filter(|held| holds(held, id)).for_each(|held| held.public_ip_address = None),
            }
            Ok(())
        };
        let sent = subscription.edit(NETWORK_INTERFACES, interface, request, edited).await?;
        match (bundled, &found.observed.replaces) {
            (None, None) => Ok(sent),
            (bundled, _) => conclude(subscription, sent, bundled.as_ref(), interface, request).await.map_err(ProviderError::unconfirmed),
        }
    }
}

fn observed(native: Resource<Value>, interfaces: Option<&ResourceIndex<NetworkInterface>>) -> Result<Observation<Address>, ProviderError> {
    let address = native.decode::<PublicIp>()?;
    let assigned = address.assignments(interfaces).ok_or_else(|| native.incomplete())?;
    let replaces = interfaces.and_then(|interfaces| address.holders().filter_map(interface_of).find_map(|interface| interfaces.get(interface)?.tag(REPLACED)).map(str::to_owned));
    native.observe(address.resource_guid, Address { ip: address.ip_address, assigned, replaces })
}

fn interface_ids(native: &Resource<Value>) -> BTreeSet<String> { native.decode::<PublicIp>().map_or_default(|address| address.holders().filter_map(interface_of).map(str::to_owned).collect()) }

// --- [BUNDLED_ADDRESSES]

async fn bundled(subscription: &Subscription, place: &Placement<'_>, interface: &str, selection: &str, ip: Option<IpAddr>) -> Result<Option<Observation<Address>>, ProviderError> {
    let machine = place.machine;
    let interfaces = Interfaces::read(subscription, machine.observed.public.first().map(|_| interface.to_owned()).into_iter().collect()).await?;
    let card = interfaces.card(interface).cloned();
    let address = card.and_then(|mut card| interfaces.public_address(configuration(&mut card, selection, ip?)?));
    let own = address.filter(|address| machine.owner.is_some() && address.owner() == machine.owner && address.properties.as_ref().is_some_and(PublicIp::is_deleted));
    let replaced = interfaces.tag(interface, REPLACED);
    let Some(id) = replaced.or_else(|| own?.id.as_deref()) else { return Ok(None) };
    Supplier::<Address>::find(subscription, Lookup::Id(id)).await
}

async fn conclude(subscription: &Subscription, assignment: Option<Operation>, bundled: Option<&Observation<Address>>, interface: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    subscription.finish(assignment.as_ref(), "assign the address", STEP_LIMIT).await?;
    let removal = OptionFuture::from(bundled.map(|bundled| discard(subscription, bundled, request))).await.transpose()?.flatten();
    subscription.finish(removal.as_ref(), "remove the address the machine was launched with", STEP_LIMIT).await?;
    let forget = |native: &mut Resource<NetworkInterface>| {
        native.tags.iter_mut().for_each(|tags| tags.retain(|tag, _| tag != REPLACED));
        Ok(())
    };
    subscription.edit(NETWORK_INTERFACES, interface, request, forget).await
}

async fn discard(subscription: &Subscription, bundled: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
    let id = &bundled.identity.id;
    let Some(current) = Supplier::<Address>::find(subscription, Lookup::Id(id)).await? else { return Ok(None) };
    let current = bundled.confirm(PROVIDER, Some(current))?;
    current.observed.assigned.is_empty().ok_or_else(|| PROVIDER.refuse(id, Refusal::State("it is assigned again")))?;
    subscription.erase(PUBLIC_ADDRESSES, &current, request).await
}

// --- [CONFIGURATIONS]

fn configuration<'interface>(interface: &'interface mut NetworkInterface, selection: &str, address: IpAddr) -> Option<&'interface mut InterfaceAddress> {
    let selected = interface_of(selection).map(|_| selection);
    let family = version(address.is_ipv4());
    let fitting = interface.ip_configurations.iter_mut().filter_map(|entry| {
        let properties = entry.properties.as_mut()?;
        let is_selected = selected.is_none_or(|selected| entry.id.as_deref().is_some_and(|id| is_same(PROVIDER, id, selected)));
        (is_selected && is_same(PROVIDER, properties.private_ip_address_version.as_deref().unwrap_or(version(true)), family)).then_some(properties)
    });
    fitting.at_most_one().unwrap_or_else(|several| several.filter(|entry| entry.primary == Some(true)).exactly_one().ok())
}

fn interface_of(configuration: &str) -> Option<&str> { ResourceId::parse(configuration)?.parent(NETWORK_INTERFACES.name, "ipConfigurations") }

const fn version(is_ipv4: bool) -> &'static str { if is_ipv4 { "IPv4" } else { "IPv6" } }
