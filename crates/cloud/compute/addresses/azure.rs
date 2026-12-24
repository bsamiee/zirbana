use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, NetworkInterface, Reference, Resource, ResourceId, ResourceType, Revision, Subscription};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Collection, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission, is_same};

use super::{Address, AddressFamily, Change, Request, selected};
use crate::disks::Attachment;
use crate::machines::azure::{NETWORK_INTERFACES, PROVIDER};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PUBLIC_ADDRESSES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "publicIPAddresses", version: NETWORK_API, expand: None };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    resource_guid: Option<String>,
    provisioning_state: Option<PollerStatus>,
    pub ip_address: Option<IpAddr>,
    ip_configuration: Option<Reference>,
    nat_gateway: Option<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Collection<Subscription> for Address {
    const ENDPOINT: ResourceType = PUBLIC_ADDRESSES;

    async fn observe(subscription: &Subscription, _: String, native: Resource<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let address = native.decode::<PublicIp>()?;
        let interface = match address.ip_configuration.and_then(|configuration| configuration.id) {
            Some(configuration) => Some(attachment(subscription, configuration).await?),
            None => None,
        };
        let gateway = address.nat_gateway.and_then(|gateway| gateway.id).map(|machine| Attachment { machine, interface: None });
        native.observe(address.resource_guid, address.provisioning_state.as_ref(), Self { ip: address.ip_address, assigned: interface.into_iter().chain(gateway).collect() })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let version = match request.family {
            AddressFamily::Ipv4 => "IPv4",
            AddressFamily::Ipv6 => "IPv6",
        };
        let body = json!({
            "location": subscription.region()?,
            "tags": { (Owner::KEY): owner },
            "sku": { "name": "Standard", "tier": "Regional" },
            "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" }
        });
        subscription.put::<Self>(&Lookup::Owner(owner).name("resource"), owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (place, interface, is_assigned) = match change {
            Change::Assign(place) | Change::Move { to: place, .. } => (place, selected(place, PROVIDER)?, true),
            Change::Unassign(place) => {
                let held = found.observed.assigned.iter().find(|held| is_same(PROVIDER, &held.machine, &place.machine.identity.id)).and_then(|held| held.interface.as_deref());
                (place, held.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("a NAT gateway holds the address")))?, false)
            }
        };
        let nic = nic_of(interface).unwrap_or(interface);
        let missing = || ProviderError::incomplete(PROVIDER, nic);
        let url = subscription.url(NETWORK_INTERFACES, nic)?;
        let mut native = subscription.client.get::<Resource<NetworkInterface>>(url.clone()).await?;
        let etag = native.etag.clone().ok_or_else(missing)?;
        let is_here = native.location.as_deref().is_some_and(|region| subscription.location.region.as_ref().is_none_or(|selected| is_same(PROVIDER, region, selected)));
        let settings = native.properties.as_mut().ok_or_else(missing)?;
        let holder = settings.virtual_machine.as_ref().and_then(|machine| machine.id.as_deref());
        (is_here && holder.is_some_and(|holder| is_same(PROVIDER, holder, &place.machine.identity.id))).ok_or_else(|| PROVIDER.refuse(nic, "the interface belongs to another region or machine"))?;
        let family = match found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))? {
            IpAddr::V4(_) => "IPv4",
            IpAddr::V6(_) => "IPv6",
        };
        let named = settings.ip_configurations.iter_mut().filter(|held| interface == nic || held.id.as_deref().is_some_and(|named| is_same(PROVIDER, named, interface)));
        let candidates = named.filter_map(|held| held.properties.as_mut()).filter(|held| held.private_ip_address_version.as_deref().is_some_and(|version| is_same(PROVIDER, version, family)));
        let candidates = candidates.collect::<Vec<_>>();
        let is_only = candidates.len() == 1;
        let configuration = candidates.into_iter().filter(|held| is_only || held.primary == Some(true)).exactly_one();
        let configuration = configuration.map_err(|_| PROVIDER.refuse(interface, "select one IP configuration of the address's family"))?;
        let assigned = configuration.public_ip_address.as_ref().and_then(|held| held.id.as_deref()).map(|held| is_same(PROVIDER, held, id));
        configuration.public_ip_address = match (is_assigned, assigned) {
            (true, None) if found.observed.assigned.is_empty() => Some(Reference { id: Some(id.clone()) }),
            (false, Some(true)) => None,
            _ => return Err(PROVIDER.refuse(interface, "the address assignment changed")),
        };
        subscription.client.change("change the public address of the network interface", Method::Put, &url, Some(Revision::Match(&etag)), request, Some(&stated(json!(native)))).await
    }
}

async fn attachment(subscription: &Subscription, configuration: String) -> Result<Attachment, ProviderError> {
    let Some(interface) = nic_of(&configuration) else { return Ok(Attachment { machine: configuration, interface: None }) };
    let held = subscription.native::<NetworkInterface>(NETWORK_INTERFACES, interface).await?.ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
    let machine = held.properties.and_then(|properties| properties.virtual_machine?.id).unwrap_or_else(|| interface.to_owned());
    Ok(Attachment { machine, interface: Some(configuration) })
}

fn nic_of(configuration: &str) -> Option<&str> { ResourceId::parse(configuration)?.parent(NETWORK_INTERFACES.name, "ipConfigurations") }
