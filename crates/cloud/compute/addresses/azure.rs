use core::{iter, net::IpAddr};
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{future::OptionFuture, stream::BoxStream};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{DeleteOption, InterfaceAddress, NETWORK_INTERFACES, NetworkInterface, PUBLIC_ADDRESSES, Reference, Resource, ResourceId, ResourceType, Subscription};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, ProviderError, Refusal, Scope, Submission, is_same};

use super::{Address, AddressFamily, Change, Request, require_interface};
use crate::disks::{Attachment, Placement};
use crate::machines::azure::{PROVIDER, current, enrich_listing, read_network_interfaces, read_resources};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    resource_guid: Option<String>,
    pub ip_address: Option<IpAddr>,
    delete_option: Option<DeleteOption>,
    ip_configuration: Option<Reference>,
    nat_gateway: Option<Reference>,
    assigned: Option<Vec<Attachment>>,
}

impl PublicIp {
    pub(crate) fn from_configuration(config: &InterfaceAddress) -> Result<Option<Resource<Self>>, ProviderError> {
        config.public_ip_address.as_ref().map(|address| PROVIDER.decode(json!(address))).transpose()
    }

    pub(crate) fn is_deleted(&self) -> bool { self.delete_option == Some(DeleteOption::Delete) }

    fn holders(&self) -> impl Iterator<Item = &str> { [&self.ip_configuration, &self.nat_gateway].into_iter().flatten().filter_map(|holder| holder.id.as_deref()) }

    fn assignments(&self, interfaces: &BTreeMap<String, Resource<NetworkInterface>>) -> Vec<Attachment> {
        let machine = |interface: &str| interfaces.get(&interface.to_ascii_lowercase())?.properties.as_ref()?.virtual_machine.as_ref()?.id.clone();
        let assigned = self.holders().map(|holder| match interface_of(holder) {
            Some(interface) => Attachment { machine: machine(interface).unwrap_or_else(|| interface.to_owned()), interface: Some(holder.to_owned()) },
            None => Attachment { machine: holder.to_owned(), interface: None },
        });
        assigned.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Address {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = PUBLIC_ADDRESSES;

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let is_assigned = |address: &Resource<Value>| address.decode::<PublicIp>().is_ok_and(|address| address.holders().next().is_some());
        enrich_listing(subscription.rows(PUBLIC_ADDRESSES, lookup), is_assigned, read_resources::<NetworkInterface>(subscription, NETWORK_INTERFACES, None, None), |address, interfaces| {
            Ok(json!({ "assigned": address.decode::<PublicIp>()?.assignments(interfaces) }))
        })
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let address = native.decode::<PublicIp>()?;
        let assigned = match &address.assigned {
            Some(assigned) => assigned.clone(),
            None => address.assignments(&read_resources(subscription, NETWORK_INTERFACES, Some(address.holders().filter_map(interface_of).collect()), None).await?),
        };
        native.observe(address.resource_guid, Self { ip: address.ip_address, assigned })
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
        let bundled = if matches!(change, Change::Unassign(_)) { None } else { bundled(subscription, place, interface, selection, found.observed.ip).await? };
        let bundled = bundled.filter(|(held, _)| !is_same(PROVIDER, held, id));
        let edited = |native: &mut Resource<NetworkInterface>| -> Result<(), ProviderError> {
            let card = native.properties.as_mut().ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
            let machine = card.virtual_machine.as_ref().and_then(|machine| machine.id.as_deref());
            machine.is_some_and(|held| is_same(PROVIDER, held, &place.machine.identity.id)).ok_or_else(|| PROVIDER.refuse(interface, Refusal::Replaced))?;
            match change {
                Change::Assign(_) | Change::Move { .. } => {
                    let ip = found.observed.ip.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                    let configuration = configuration(card, selection, ip).ok_or_else(|| PROVIDER.refuse(selection, "select one IP configuration of the address's family"))?;
                    let is_free = configuration.public_ip_address.is_none() || iter::once(id).chain(bundled.iter().map(|(previous, _)| previous)).any(|address| holds(configuration, address));
                    is_free.ok_or_else(|| PROVIDER.refuse(selection, Refusal::State("another address is assigned there. Unassign it first")))?;
                    configuration.public_ip_address = Some(Reference { id: Some(id.clone()), ..Reference::default() });
                }
                Change::Unassign(_) => card.ip_configurations.iter_mut().filter_map(|held| held.properties.as_mut()).filter(|held| holds(held, id)).for_each(|held| held.public_ip_address = None),
            }
            Ok(())
        };
        let sent = subscription.edit(NETWORK_INTERFACES, interface, request, edited).await?;
        match bundled {
            None => Ok(sent),
            Some((replaced, guid)) => async {
                OptionFuture::from(sent.as_ref().map(|sent| subscription.finish(sent, "assign the address"))).await.transpose()?;
                let url = subscription.url(PUBLIC_ADDRESSES, &replaced)?;
                let Some(held) = subscription.client.resource::<PublicIp>(&url).await? else { return Ok(None) };
                let address = held.properties.as_ref().ok_or_else(|| held.incomplete())?;
                (held.owner() == place.machine.owner && address.resource_guid.as_ref() == Some(&guid) && address.holders().next().is_none())
                    .ok_or_else(|| PROVIDER.refuse(&replaced, Refusal::Replaced))?;
                let revision = held.etag.as_deref().ok_or_else(|| held.incomplete())?;
                subscription.discard(PUBLIC_ADDRESSES, &replaced, Some(revision), request).await
            }
            .await
            .map_err(ProviderError::unconfirmed),
        }
    }
}

async fn bundled(subscription: &Subscription, place: &Placement<'_>, interface: &str, selection: &str, ip: Option<IpAddr>) -> Result<Option<(String, String)>, ProviderError> {
    let machine = place.machine;
    let read = (!machine.observed.public.is_empty()).then_some(interface).into_iter().collect();
    let card = read_network_interfaces(subscription, read).await?.into_values().next().and_then(|card| card.properties);
    let address = card.and_then(|mut card| PublicIp::from_configuration(configuration(&mut card, selection, ip?)?).transpose()).transpose()?;
    let own = address.filter(|held| machine.owner.is_some() && held.owner() == machine.owner && held.properties.as_ref().is_some_and(PublicIp::is_deleted));
    Ok(own.and_then(|held| held.id.zip(held.properties?.resource_guid)))
}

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
