use core::{iter, net::IpAddr};
use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{DeleteOption, InterfaceAddress, NETWORK_INTERFACES, NetworkInterface, PUBLIC_ADDRESSES, Reference, Resource, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Observation, Owner, ProviderError, Refusal, is_same};

use super::{Launch, PROVIDER};
use crate::machines::{self, Machine, NetworkAttachment, Request};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    pub(crate) resource_guid: Option<String>,
    pub(crate) ip_address: Option<IpAddr>,
    pub(crate) delete_option: Option<DeleteOption>,
    pub(crate) ip_configuration: Option<Reference>,
    pub(crate) nat_gateway: Option<Reference>,
}

impl PublicIp {
    pub(crate) fn is_deleted(&self) -> bool { self.delete_option == Some(DeleteOption::Delete) }
}

pub(crate) struct Interfaces {
    cards: ResourceIndex<NetworkInterface>,
    addresses: ResourceIndex<PublicIp>,
}

pub(super) struct MarkedResource<'index> {
    pub card: &'index str,
    pub kind: ResourceType,
    pub id: &'index str,
    pub mark: Owner,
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

    pub(crate) fn card(&self, id: &str) -> Option<&NetworkInterface> { self.cards.properties(id) }

    pub(crate) fn tag(&self, id: &str, tag: &str) -> Option<&str> { self.cards.get(id)?.tag(tag) }

    pub(crate) fn public_address(&self, configuration: &InterfaceAddress) -> Option<&Resource<PublicIp>> { self.addresses.get(configuration.public_ip_address.as_ref()?.id.as_deref()?) }

    pub(super) fn addresses(&self, attached: &[machines::NetworkInterface]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
        let cards = attached.iter().sorted_by_key(|interface| !interface.primary).filter_map(|interface| self.cards.get(&interface.id));
        let configurations = cards.flat_map(configurations).sorted_by_key(|configuration| configuration.primary != Some(true)).collect::<Vec<_>>();
        let public = configurations.iter().filter_map(|configuration| self.public_address(configuration)?.properties.as_ref()?.ip_address).collect();
        let private = configurations.iter().filter_map(|configuration| configuration.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
        Ok((public, private.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read an assigned IP address"))?))
    }

    pub(super) fn marked(&self) -> impl Iterator<Item = MarkedResource<'_>> {
        self.cards.values().flat_map(move |card| {
            let public = configurations(card).filter_map(move |configuration| self.public_address(configuration));
            let deleted = public.filter(|address| address.properties.as_ref().is_some_and(PublicIp::is_deleted));
            let parts = iter::once((NETWORK_INTERFACES, card.id.as_deref(), card.owner())).chain(deleted.map(|address| (PUBLIC_ADDRESSES, address.id.as_deref(), address.owner())));
            parts.filter_map(move |(kind, id, mark)| Some(MarkedResource { card: card.id.as_deref()?, kind, id: id?, mark: mark? }))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn configurations(card: &Resource<NetworkInterface>) -> impl Iterator<Item = &InterfaceAddress> {
    card.properties.iter().flat_map(|settings| &settings.ip_configurations).filter_map(|configuration| configuration.properties.as_ref())
}

pub(super) async fn network(subscription: &Subscription, launch: &Launch, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    match (&launch.network_interface, request.network) {
        (Some(id), attachment) => {
            OptionFuture::from(attachment.map(|attachment| check_interface(subscription, id, attachment))).await.transpose()?;
            Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
        }
        (None, Some(NetworkAttachment { ipv6: Some(_), .. })) =>
            Err(PROVIDER.refuse(request.name, Refusal::Unsupported("a new server gets IPv4 addresses alone. Name a network interface that has IPv6"))),
        (None, Some(attachment)) => {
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
                "enableIPForwarding": attachment.ip_forwarding,
                "ipConfigurations": [{
                    "name": "primary",
                    "properties": { "primary": true, "subnet": { "id": attachment.subnet }, "publicIPAddressConfiguration": (!launch.private).then_some(address) }
                }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": Owner::name("interface", owner), "tags": tags, "properties": settings }] }))
        }
        (None, None) => Err(PROVIDER.refuse(request.name, "a virtual machine needs a network, or the ID of a network interface")),
    }
}

async fn check_interface(subscription: &Subscription, id: &str, attachment: &NetworkAttachment) -> Result<(), ProviderError> {
    let resource = subscription.client.find::<Resource<NetworkInterface>>(&subscription.url(NETWORK_INTERFACES, id)?).await?;
    let interface = resource.and_then(|native| native.properties).ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    let is_joined = interface.ip_configurations.iter().filter_map(|part| part.properties.as_ref()?.subnet.as_ref()?.id.as_deref()).any(|subnet| is_same(PROVIDER, subnet, &attachment.subnet));
    let is_usable = is_joined && (!attachment.ip_forwarding || interface.enable_ip_forwarding == Some(true));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another subnet, or forwards no traffic"))
}
