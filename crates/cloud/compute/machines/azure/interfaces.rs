use core::{iter, net::IpAddr};
use std::collections::BTreeSet;

use itertools::Itertools;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{InterfaceAddress, NETWORK_INTERFACES, NetworkInterface, PROVIDER, PUBLIC_ADDRESSES, PublicAddress, Resource, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Observation, Owner, ProviderError, Refusal};

use super::{Interface, Launch};
use crate::machines::{self, Machine, Request};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Interfaces {
    cards: ResourceIndex<NetworkInterface>,
    addresses: ResourceIndex<PublicAddress>,
}

impl Interfaces {
    pub(crate) async fn read(subscription: &Subscription, ids: BTreeSet<String>) -> Result<Self, ProviderError> {
        let cards = subscription.related::<NetworkInterface>(NETWORK_INTERFACES, ids).await?;
        let public = cards.values().flat_map(configurations).filter_map(|configuration| configuration.public_ip_address.as_ref()?.id.clone()).collect();
        Ok(Self { cards, addresses: subscription.related(PUBLIC_ADDRESSES, public).await? })
    }

    pub(super) async fn of(subscription: &Subscription, machine: &Observation<Machine>) -> Result<Self, ProviderError> {
        Self::read(subscription, machine.observed.interfaces.iter().map(|interface| interface.id.clone()).collect()).await
    }

    pub(crate) fn public_address(&self, configuration: &InterfaceAddress) -> Option<&Resource<PublicAddress>> { self.addresses.get(configuration.public_ip_address.as_ref()?.id.as_deref()?) }

    pub(super) fn addresses(&self, attached: &[machines::NetworkInterface]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
        let cards = attached.iter().sorted_by_key(|interface| !interface.primary).filter_map(|interface| self.cards.get(&interface.id));
        let configurations = cards.flat_map(configurations).sorted_by_key(|configuration| configuration.primary != Some(true)).collect::<Vec<_>>();
        let public = configurations.iter().filter_map(|configuration| self.public_address(configuration)?.properties.ip_address).collect();
        let private = configurations.iter().filter_map(|configuration| configuration.private_ip_address.as_deref()).filter(|address| !address.contains('/'));
        Ok((public, machines::addresses(PROVIDER, private)?))
    }

    pub(super) fn marked<'index>(&'index self, card: &str) -> impl Iterator<Item = (ResourceType, &'index str, Owner)> + use<'index> {
        self.cards.get(card).into_iter().flat_map(move |card| {
            let public = configurations(card).filter_map(move |configuration| self.public_address(configuration));
            let bundled = public.filter(|address| address.properties.is_bundled());
            let parts = iter::once((NETWORK_INTERFACES, card.id.as_deref(), card.owner())).chain(bundled.map(|address| (PUBLIC_ADDRESSES, address.id.as_deref(), address.owner())));
            parts.filter_map(|(kind, id, mark)| Some((kind, id?, mark?)))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn configurations(card: &Resource<NetworkInterface>) -> impl Iterator<Item = &InterfaceAddress> { card.properties.ip_configurations.iter().map(|configuration| &configuration.properties) }

pub(super) fn network(request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    let Launch { interface, subnet, ip_forwarding, .. } = request.launch::<Launch>(PROVIDER)?;
    match (interface, subnet) {
        (Interface::Existing(id), _) => Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] })),
        (Interface::New { public_ip }, Some(subnet)) => {
            let tags = json!({ (Owner::KEY): owner });
            let address = json!({
                "name": Owner::name("address", owner),
                "tags": tags,
                "sku": { "name": "Standard", "tier": "Regional" },
                "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
            });
            let settings = json!({
                "primary": true,
                "deleteOption": "Delete",
                "enableIPForwarding": ip_forwarding,
                "ipConfigurations": [{
                    "name": "primary",
                    "properties": { "primary": true, "subnet": { "id": subnet }, "publicIPAddressConfiguration": public_ip.then_some(address) }
                }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": Owner::name("interface", owner), "tags": tags, "properties": settings }] }))
        }
        (Interface::New { .. }, None) => Err(PROVIDER.refuse(request.name, "a new network interface needs a subnet")),
    }
}

pub(super) async fn check_interface(subscription: &Subscription, Launch { interface, subnet, ip_forwarding, .. }: &Launch) -> Result<(), ProviderError> {
    let Interface::Existing(id) = interface else { return Ok(()) };
    let resource = subscription.client.find::<Resource<NetworkInterface>>(&subscription.url(NETWORK_INTERFACES, id)?).await?;
    let card = resource.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?.properties;
    let mut subnets = card.ip_configurations.iter().filter_map(|part| part.properties.subnet.as_ref()?.id.as_deref());
    let is_joined = subnet.as_deref().is_none_or(|expected| subnets.any(|subnet| subnet.eq_ignore_ascii_case(expected)));
    let is_usable = is_joined && (!ip_forwarding || card.enable_ip_forwarding == Some(true));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another subnet, or forwards no traffic"))
}
