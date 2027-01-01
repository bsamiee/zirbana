use core::{iter, net::IpAddr};

use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{
    InterfaceAddress, NETWORK_INTERFACES, NetworkInterface, PROVIDER, PUBLIC_ADDRESSES, PublicAddress, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription,
};
use zirbana_accounts::{Kind, Mutations, Observation, Operation, ProviderError, Refusal, Submission, gone};

use super::{Address, AddressFamily, Request, require_interface};
use crate::attachments::{Attachment, Change, Placement};
use crate::machines::Machine;
use crate::machines::azure::interfaces::Interfaces;

// --- [VALUES] --------------------------------------------------------------------------

const REPLACED: &str = "replaced-address";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind<Subscription> for Address {
    type Native = Resource<PublicAddress>;
    type Related = Option<(ResourceIndex<NetworkInterface>, ResourceIndex<PublicAddress>)>;

    const ENDPOINT: ResourceType = PUBLIC_ADDRESSES;

    async fn related(subscription: &Subscription, addresses: &[Resource<PublicAddress>]) -> Result<Self::Related, ProviderError> {
        let interfaces = addresses.iter().flat_map(holders).filter_map(interface_of).map(str::to_owned).collect();
        let cards = subscription.related::<NetworkInterface>(NETWORK_INTERFACES, interfaces).await?;
        let former = cards.values().filter_map(|card| card.tag(REPLACED)).map(str::to_owned).collect();
        Ok(Some((cards, subscription.related(PUBLIC_ADDRESSES, former).await?)))
    }

    fn observe(_: &Subscription, native: Resource<PublicAddress>, related: &Self::Related) -> Result<Observation<Self>, ProviderError> {
        let (cards, addresses) = related.as_ref().map(|(cards, addresses)| (cards, addresses)).unzip();
        let card = |interface: &str| cards.map(|cards| cards.get(interface));
        let attached = holders(&native).map(|holder| match interface_of(holder) {
            None => Some(Attachment { machine: holder.to_owned(), .. }),
            Some(interface) => {
                let machine = card(interface)?.and_then(|card| card.properties.virtual_machine.as_ref()?.id.as_deref());
                Some(Attachment { machine: machine.unwrap_or(interface).to_owned(), interface: Some(holder.to_owned()), .. })
            }
        });
        let attached = attached.collect::<Option<_>>().ok_or_else(|| native.incomplete())?;
        let replaced = |card: &Resource<NetworkInterface>| {
            let former = addresses?.get(card.tag(REPLACED)?)?;
            (former.owner().is_some() && former.owner() == card.owner() && former.properties.ip_configuration.is_none()).then(|| former.id.clone())?
        };
        let replaces = holders(&native).filter_map(interface_of).find_map(|interface| replaced(card(interface)??));
        let (native, PublicAddress { resource_guid, ip_address: ip, .. }) = native.into_parts();
        native.observe(resource_guid, Self { ip, attached, replaces })
    }

    fn check(_: &Subscription, request: &Request<'_>) -> Result<(), ProviderError> { request.check_regional(PROVIDER) }

    async fn create(subscription: &Subscription, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let version = match request.family {
            AddressFamily::Ipv4 => "IPv4",
            AddressFamily::Ipv6(_) => "IPv6",
        };
        let body = json!({
            "sku": { "name": "Standard", "tier": "Regional" },
            "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn apply(subscription: &Subscription, address: &Observation<Self>, change: &Self::Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        let (id, attached) = (&address.identity.id, address.observed.attached.first());
        let Change::Attach { to, .. } = change else { return Mutations::new().then(attached.map(|held| unassign(subscription, id, held, request))).await };
        let selection = require_interface(to, PROVIDER)?;
        let place = Attachment::from(Placement { interface: Some(selection), ..*to });
        match (attached, &address.observed.replaces) {
            (Some(held), _) if !held.is_at(&place) => unassign(subscription, id, held, request).await,
            (Some(_), Some(former)) => gone(subscription.discard(PUBLIC_ADDRESSES, former, None, request).await),
            (Some(_) | None, _) => assign(subscription, address, to, selection, request).await,
        }
    }
}

fn holders(address: &Resource<PublicAddress>) -> impl Iterator<Item = &str> {
    let holders = [&address.properties.ip_configuration, &address.properties.nat_gateway];
    holders.into_iter().flatten().filter_map(|holder| holder.id.as_deref())
}

// --- [ASSIGNMENTS]

async fn unassign(subscription: &Subscription, id: &str, attachment: &Attachment, request: Uuid) -> Result<Operation, ProviderError> {
    let interface = attachment.interface.as_deref().and_then(interface_of).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("no network interface holds it")))?;
    let clear = |native: &mut Resource<NetworkInterface>| {
        let configurations = native.properties.ip_configurations.iter_mut().map(|entry| &mut entry.properties);
        configurations.filter(|configuration| has(configuration, id)).for_each(|configuration| configuration.public_ip_address = None);
        Ok(())
    };
    subscription.edit(NETWORK_INTERFACES, interface, request, clear).await
}

async fn assign(subscription: &Subscription, address: &Observation<Address>, place: &Placement<'_>, selection: &str, request: Uuid) -> Result<Operation, ProviderError> {
    let (id, interface) = (&address.identity.id, interface_of(selection).unwrap_or(selection));
    let ip = address.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
    Machine::current(subscription, place.machine).await?;
    let interfaces = Interfaces::read(subscription, place.machine.observed.public.first().map(|_| interface.to_owned()).into_iter().collect()).await?;
    let is_bundled = |address: &&Resource<PublicAddress>| place.machine.owner.is_some() && address.owner() == place.machine.owner && address.properties.is_bundled();
    let edited = |native: &mut Resource<NetworkInterface>| -> Result<(), ProviderError> {
        let card = &mut native.properties;
        let machine = card.virtual_machine.as_ref().and_then(|machine| machine.id.as_deref());
        machine.is_some_and(|machine| machine.eq_ignore_ascii_case(&place.machine.identity.id)).ok_or_else(|| PROVIDER.refuse(interface, Refusal::Replaced))?;
        let configuration = configuration(card, selection, ip).ok_or_else(|| PROVIDER.refuse(selection, "select one IP configuration of the address's family"))?;
        let bundled = interfaces.public_address(configuration).filter(is_bundled).and_then(|address| address.id.clone()).filter(|bundled| !bundled.eq_ignore_ascii_case(id));
        let is_free = configuration.public_ip_address.is_none() || iter::once(id).chain(&bundled).any(|address| has(configuration, address));
        is_free.ok_or_else(|| PROVIDER.refuse(selection, Refusal::State("another address is assigned there. Unassign it first")))?;
        configuration.public_ip_address = Some(Reference { id: Some(id.clone()), ..Reference::default() });
        native.tags.get_or_insert_default().extend(bundled.iter().map(|bundled| (REPLACED.to_owned(), bundled.clone())));
        Ok(())
    };
    subscription.edit(NETWORK_INTERFACES, interface, request, edited).await
}

// --- [CONFIGURATIONS]

fn configuration<'interface>(interface: &'interface mut NetworkInterface, selection: &str, address: IpAddr) -> Option<&'interface mut InterfaceAddress> {
    let selected = interface_of(selection).map(|_| selection);
    let is_fitting = |entry: &&mut Resource<InterfaceAddress>| {
        selected.is_none_or(|selected| entry.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(selected)))
            && entry.properties.private_ip_address_version.as_deref().is_some_and(|version| version.eq_ignore_ascii_case("IPv6")) == address.is_ipv6()
    };
    let fitting = interface.ip_configurations.iter_mut().filter(is_fitting).map(|entry| &mut entry.properties);
    fitting.at_most_one().unwrap_or_else(|several| several.filter(|entry| entry.primary == Some(true)).exactly_one().ok())
}

fn has(configuration: &InterfaceAddress, address: &str) -> bool {
    configuration.public_ip_address.as_ref().and_then(|public| public.id.as_deref()).is_some_and(|public| public.eq_ignore_ascii_case(address))
}

fn interface_of(configuration: &str) -> Option<&str> { ResourceId::parse(configuration)?.parent(NETWORK_INTERFACES.name, "ipConfigurations") }
