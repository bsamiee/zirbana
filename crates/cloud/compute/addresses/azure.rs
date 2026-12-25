use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{InterfaceAddress, NETWORK_API, NetworkInterface, Reference, Resource, ResourceId, ResourceType, Subscription};
use zirbana_accounts::{Kind, Observation, Operation, Owner, ProviderError, Refusal, Submission, is_same};

use super::{Address, AddressFamily, Change, Request, selected};
use crate::disks::Attachment;
use crate::machines::azure::{NETWORK_INTERFACES, PROVIDER};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PUBLIC_ADDRESSES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "publicIPAddresses", version: NETWORK_API };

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
impl Kind<Subscription> for Address {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = PUBLIC_ADDRESSES;

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let address = native.decode::<PublicIp>()?;
        let holders = [address.ip_configuration, address.nat_gateway].into_iter().flatten().filter_map(|holder| holder.id);
        let assigned = join_all(holders.map(|holder| attachment(subscription, holder))).await.into_iter().collect::<Result<_, _>>()?;
        native.observe(address.resource_guid, address.provisioning_state.as_ref(), Self { ip: address.ip_address, assigned })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({
            "sku": { "name": "Standard", "tier": "Regional" },
            "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version(request.family == AddressFamily::Ipv4), "deleteOption": "Detach" }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let (Change::Assign(place) | Change::Move { to: place, .. } | Change::Unassign(place)) = change;
        let selection = selected(place, PROVIDER)?;
        let is_held = |held: &InterfaceAddress| held.public_ip_address.as_ref().and_then(|address| address.id.as_deref()).is_some_and(|held| is_same(PROVIDER, held, id));
        let edited = |interface: &mut NetworkInterface| -> Result<(), ProviderError> {
            match change {
                Change::Assign(_) | Change::Move { .. } => {
                    let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                    let configuration = configuration(interface, selection, ip).ok_or_else(|| PROVIDER.refuse(selection, "select one IP configuration of the address's family"))?;
                    (configuration.public_ip_address.is_none() || is_held(configuration))
                        .ok_or_else(|| PROVIDER.refuse(selection, Refusal::State("another address is assigned there. Unassign it first")))?;
                    configuration.public_ip_address = Some(Reference { id: Some(id.clone()), ..Reference::default() });
                }
                Change::Unassign(_) => interface.ip_configurations.iter_mut().filter_map(|held| held.properties.as_mut()).filter(|held| is_held(held)).for_each(|held| held.public_ip_address = None),
            }
            Ok(())
        };
        subscription.edit::<NetworkInterface>(NETWORK_INTERFACES, interface_of(selection).unwrap_or(selection), request, edited).await
    }
}

async fn attachment(subscription: &Subscription, holder: String) -> Result<Attachment, ProviderError> {
    let Some(interface) = interface_of(&holder) else { return Ok(Attachment { machine: holder, interface: None }) };
    let held = subscription.client.find::<Resource<NetworkInterface>>(&subscription.url(NETWORK_INTERFACES, interface)?).await?;
    let machine = held.and_then(|held| held.properties?.virtual_machine?.id).unwrap_or_else(|| interface.to_owned());
    Ok(Attachment { machine, interface: Some(holder) })
}

fn configuration<'interface>(interface: &'interface mut NetworkInterface, selection: &str, address: IpAddr) -> Option<&'interface mut InterfaceAddress> {
    let is_selected = |held: &Resource<InterfaceAddress>| interface_of(selection).is_none() || held.id.as_deref().is_some_and(|id| is_same(PROVIDER, id, selection));
    let selected = interface.ip_configurations.iter_mut().filter(|held| is_selected(held)).filter_map(|held| held.properties.as_mut());
    let fitting = selected.filter(|held| is_same(PROVIDER, held.private_ip_address_version.as_deref().unwrap_or(version(true)), version(address.is_ipv4()))).collect::<Vec<_>>();
    let is_only = fitting.len() == 1;
    fitting.into_iter().filter(|held| is_only || held.primary == Some(true)).exactly_one().ok()
}

fn interface_of(configuration: &str) -> Option<&str> {
    let interface = ResourceId::parse(configuration)?.parent(NETWORK_INTERFACES.name, "ipConfigurations")?;
    ResourceId::parse(interface)?.parent("providers", NETWORK_INTERFACES.name).map(|_| interface)
}

const fn version(is_ipv4: bool) -> &'static str { if is_ipv4 { "IPv4" } else { "IPv6" } }
