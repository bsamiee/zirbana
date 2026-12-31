use core::{iter, net::IpAddr};

use async_trait::async_trait;
use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{InterfaceAddress, NETWORK_INTERFACES, NetworkInterface, PUBLIC_ADDRESSES, PublicAddress, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Lookup, Mutations, Natives, Observation, Operation, Ownership, ProviderError, Refusal, Scope, Submission, Supplier};

use super::{Address, AddressFamily, Request, require_interface};
use crate::attachments::{Attachment, Change, Placement};
use crate::machines::Machine;
use crate::machines::azure::{PROVIDER, interfaces::Interfaces};

// --- [VALUES] --------------------------------------------------------------------------

const REPLACED: &str = "replaced-address";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Address {
    type Native = Resource<PublicAddress>;
    type Related = Option<ResourceIndex<NetworkInterface>>;

    const ENDPOINT: ResourceType = PUBLIC_ADDRESSES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn related(subscription: &Subscription, addresses: &[Resource<PublicAddress>]) -> Result<Self::Related, ProviderError> {
        let interfaces = addresses.iter().flat_map(holders).filter_map(interface_of).map(str::to_owned).collect();
        subscription.related(NETWORK_INTERFACES, interfaces).await.map(Some)
    }

    fn observe(_: &Subscription, native: Resource<PublicAddress>, interfaces: &Self::Related) -> Result<Observation<Self>, ProviderError> {
        let card = |interface: &str| interfaces.as_ref().map(|interfaces| interfaces.get(interface));
        let attached = holders(&native).map(|holder| match interface_of(holder) {
            None => Some(Attachment { machine: holder.to_owned(), .. }),
            Some(interface) => {
                let machine = card(interface)?.and_then(|card| card.properties.as_ref()?.virtual_machine.as_ref()?.id.as_deref());
                Some(Attachment { machine: machine.unwrap_or(interface).to_owned(), interface: Some(holder.to_owned()), .. })
            }
        });
        let attached = attached.collect::<Option<_>>().ok_or_else(|| native.incomplete())?;
        let replaces = holders(&native).filter_map(interface_of).find_map(|interface| card(interface)??.tag(REPLACED)).map(str::to_owned);
        let (native, PublicAddress { resource_guid, ip_address: ip, .. }) = native.into_parts()?;
        native.observe(resource_guid, Self { ip, attached, replaces })
    }

    fn check(_: &Subscription, request: &Request<'_>) -> Result<(), ProviderError> { request.check_regional(PROVIDER) }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({
            "sku": { "name": "Standard", "tier": "Regional" },
            "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version(request.family == AddressFamily::Ipv4), "deleteOption": "Detach" }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn apply(subscription: &Subscription, address: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        let (id, attached) = (&address.identity.id, address.observed.attached.first());
        let Change::Attach { to, .. } = change else { return Mutations::new().then(attached.map(|attachment| unassign(subscription, id, attachment, request))).await };
        let selection = require_interface(to, PROVIDER)?;
        let left = attached.filter(|attachment| !attachment.is_at(&Placement { interface: Some(selection), ..*to }.into()));
        let freed = left.map(async |attachment| subscription.finish(&unassign(subscription, id, attachment, request).await?, "unassign the address", subscription.limits().step).await);
        Mutations::new().then(freed).then([assign(subscription, address, to, selection, request)]).await
    }
}

fn holders(address: &Resource<PublicAddress>) -> impl Iterator<Item = &str> {
    let holders = address.properties.iter().flat_map(|address| [&address.ip_configuration, &address.nat_gateway]);
    holders.flatten().filter_map(|holder| holder.id.as_deref())
}

// --- [ASSIGNMENT]

async fn unassign(subscription: &Subscription, id: &str, attachment: &Attachment, request: Uuid) -> Result<Operation, ProviderError> {
    let interface = attachment.interface.as_deref().and_then(interface_of).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("no network interface holds it")))?;
    let clear = |native: &mut Resource<NetworkInterface>| {
        let configurations = native.properties.iter_mut().flat_map(|card| &mut card.ip_configurations).filter_map(|entry| entry.properties.as_mut());
        configurations.filter(|configuration| has(configuration, id)).for_each(|configuration| configuration.public_ip_address = None);
        Ok(())
    };
    subscription.edit(NETWORK_INTERFACES, interface, request, clear).await
}

async fn assign(subscription: &Subscription, address: &Observation<Address>, place: &Placement<'_>, selection: &str, request: Uuid) -> Result<Operation, ProviderError> {
    let (id, interface) = (&address.identity.id, interface_of(selection).unwrap_or(selection));
    let ip = address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
    Machine::current(subscription, place.machine).await?;
    let bundled = bundled(subscription, place, interface, selection, ip).await?.filter(|bundled| !bundled.identity.id.eq_ignore_ascii_case(id));
    let edited = |native: &mut Resource<NetworkInterface>| -> Result<(), ProviderError> {
        let card = native.properties.as_mut().ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
        let machine = card.virtual_machine.as_ref().and_then(|machine| machine.id.as_deref());
        machine.is_some_and(|machine| machine.eq_ignore_ascii_case(&place.machine.identity.id)).ok_or_else(|| PROVIDER.refuse(interface, Refusal::Replaced))?;
        let configuration = configuration(card, selection, ip).ok_or_else(|| PROVIDER.refuse(selection, "select one IP configuration of the address's family"))?;
        let is_free = configuration.public_ip_address.is_none() || iter::once(id).chain(bundled.iter().map(|bundled| &bundled.identity.id)).any(|address| has(configuration, address));
        is_free.ok_or_else(|| PROVIDER.refuse(selection, Refusal::State("another address is assigned there. Unassign it first")))?;
        configuration.public_ip_address = Some(Reference { id: Some(id.clone()), ..Reference::default() });
        native.tags.get_or_insert_default().extend(bundled.iter().map(|bundled| (REPLACED.to_owned(), bundled.identity.id.clone())));
        Ok(())
    };
    let sent = subscription.edit(NETWORK_INTERFACES, interface, request, edited).await?;
    match (&bundled, &address.observed.replaces) {
        (None, None) => Ok(sent),
        (bundled, _) => conclude(subscription, &sent, bundled.as_ref(), interface, request).await.map_err(ProviderError::unconfirmed),
    }
}

// --- [BUNDLED_ADDRESSES]

async fn bundled(subscription: &Subscription, Placement { machine, .. }: &Placement<'_>, interface: &str, selection: &str, ip: IpAddr) -> Result<Option<Observation<Address>>, ProviderError> {
    let interfaces = Interfaces::read(subscription, machine.observed.public.first().map(|_| interface.to_owned()).into_iter().collect()).await?;
    let card = interfaces.card(interface).cloned();
    let address = card.and_then(|mut card| interfaces.public_address(configuration(&mut card, selection, ip)?));
    let own = address.filter(|address| machine.owner.is_some() && address.owner() == machine.owner && address.properties.as_ref().is_some_and(PublicAddress::is_bundled));
    let replaced = interfaces.tag(interface, REPLACED);
    let Some(id) = replaced.or_else(|| own?.id.as_deref()) else { return Ok(None) };
    Supplier::<Address>::find(subscription, Lookup::Id(id)).await
}

async fn conclude(subscription: &Subscription, assignment: &Operation, bundled: Option<&Observation<Address>>, interface: &str, request: Uuid) -> Result<Operation, ProviderError> {
    let limit = subscription.limits().step;
    subscription.finish(assignment, "assign the address", limit).await?;
    let removal = Mutations::new().then(bundled.map(|bundled| discard(subscription, bundled, request))).await?;
    subscription.finish(&removal, "remove the address the machine was launched with", limit).await?;
    let forget = |native: &mut Resource<NetworkInterface>| {
        native.tags.iter_mut().for_each(|tags| tags.retain(|tag, _| tag != REPLACED));
        Ok(())
    };
    subscription.edit(NETWORK_INTERFACES, interface, request, forget).await
}

async fn discard(subscription: &Subscription, bundled: &Observation<Address>, request: Uuid) -> Result<Operation, ProviderError> {
    let id = &bundled.identity.id;
    let Some(current) = Supplier::<Address>::find(subscription, Lookup::Id(id)).await? else { return Ok(Operation::default()) };
    let current = bundled.confirm(PROVIDER, Some(current))?;
    current.observed.attached.is_empty().ok_or_else(|| PROVIDER.refuse(id, Refusal::State("it is assigned again")))?;
    Natives::<Resource<PublicAddress>>::erase(subscription, PUBLIC_ADDRESSES, &current, request).await
}

// --- [CONFIGURATIONS]

fn configuration<'interface>(interface: &'interface mut NetworkInterface, selection: &str, address: IpAddr) -> Option<&'interface mut InterfaceAddress> {
    let selected = interface_of(selection).map(|_| selection);
    let family = version(address.is_ipv4());
    let fitting = interface.ip_configurations.iter_mut().filter_map(|entry| {
        let properties = entry.properties.as_mut()?;
        let is_selected = selected.is_none_or(|selected| entry.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(selected)));
        (is_selected && properties.private_ip_address_version.as_deref().unwrap_or(version(true)).eq_ignore_ascii_case(family)).then_some(properties)
    });
    fitting.at_most_one().unwrap_or_else(|several| several.filter(|entry| entry.primary == Some(true)).exactly_one().ok())
}

fn has(configuration: &InterfaceAddress, address: &str) -> bool {
    configuration.public_ip_address.as_ref().and_then(|public| public.id.as_deref()).is_some_and(|public| public.eq_ignore_ascii_case(address))
}

fn interface_of(configuration: &str) -> Option<&str> { ResourceId::parse(configuration)?.parent(NETWORK_INTERFACES.name, "ipConfigurations") }

const fn version(is_ipv4: bool) -> &'static str { if is_ipv4 { "IPv4" } else { "IPv6" } }
