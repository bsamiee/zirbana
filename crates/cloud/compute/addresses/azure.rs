use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NetworkInterface, Reference, Resource, ResourceId, Revision, Subscription};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Scope, Submission, Supplier, is_same};

use super::{Address, AddressFamily, Change, Request, selected};
use crate::disks::Attachment;
use crate::machines::Machine;
use crate::machines::azure::{CONCURRENT_READS, NETWORK_INTERFACES, PROVIDER, PUBLIC_ADDRESSES};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    resource_guid: Option<String>,
    provisioning_state: Option<PollerStatus>,
    pub ip_address: Option<String>,
    ip_configuration: Option<Reference>,
    nat_gateway: Option<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Address> for Subscription {
    fn list(&self) -> Discovery<'_, Address> { self.list::<PublicIp>(PUBLIC_ADDRESSES).map_ok(move |native| observe(self, native)).try_buffered(CONCURRENT_READS).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        match self.find::<PublicIp>(PUBLIC_ADDRESSES, lookup, None).await? {
            Some(native) => observe(self, native).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let version = match request.family {
            AddressFamily::Ipv4 => "IPv4",
            AddressFamily::Ipv6 => "IPv6",
        };
        let properties = json!({ "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" });
        let body = json!({ "sku": { "name": "Standard", "tier": "Regional" }, "properties": properties });
        self.create(PUBLIC_ADDRESSES, &Lookup::Owner(owner).name("resource"), owner, body).await
    }

    async fn mark(&self, found: &Observation<Address>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(PUBLIC_ADDRESSES, &found.identity.id, owner).await }

    async fn apply(&self, found: &Observation<Address>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match change {
            Change::Assign(place) | Change::Move { to: place, .. } => reassign(self, found, place.machine, selected(place, PROVIDER)?, request, true).await,
            Change::Unassign(place) => {
                let held = found.observed.assigned.iter().find(|held| is_same(PROVIDER, &held.machine, &place.machine.identity.id)).and_then(|held| held.interface.as_deref());
                let interface = held.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("a NAT gateway holds the address")))?;
                reassign(self, found, place.machine, interface, request, false).await
            }
        }
    }

    async fn delete(&self, found: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(PUBLIC_ADDRESSES, Method::Delete, found, request, None).await }
}

async fn observe(subscription: &Subscription, native: Resource<PublicIp>) -> Result<Observation<Address>, ProviderError> {
    let properties = native.properties.as_ref().ok_or_else(|| ProviderError::incomplete(PROVIDER, native.id.as_deref().unwrap_or("a public address")))?;
    let ip = properties.ip_address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the public address"))?;
    let interface = match properties.ip_configuration.as_ref().and_then(|configuration| configuration.id.clone()) {
        Some(configuration) => Some(attachment(subscription, configuration).await?),
        None => None,
    };
    let gateway = properties.nat_gateway.as_ref().and_then(|gateway| gateway.id.clone()).map(|machine| Attachment { machine, interface: None });
    let address = Address { ip, assigned: interface.into_iter().chain(gateway).collect() };
    native.observe(|_, held| Some((held.resource_guid.clone()?, held.provisioning_state.clone(), address)))
}

async fn attachment(subscription: &Subscription, configuration: String) -> Result<Attachment, ProviderError> {
    match nic_of(&configuration) {
        Some(interface) => {
            let held = subscription.find::<NetworkInterface>(NETWORK_INTERFACES, Lookup::Id(interface), None).await?.ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
            let machine = held.properties.and_then(|properties| properties.virtual_machine?.id).unwrap_or_else(|| interface.to_owned());
            Ok(Attachment { machine, interface: Some(configuration) })
        }
        None => Ok(Attachment { machine: configuration, interface: None }),
    }
}

async fn reassign(
    subscription: &Subscription,
    address: &Observation<Address>,
    machine: &Observation<Machine>,
    interface: &str,
    request: Uuid,
    attach: bool,
) -> Result<Option<Operation>, ProviderError> {
    let nic = nic_of(interface).unwrap_or(interface);
    let exact = !is_same(PROVIDER, interface, nic);
    let url = subscription.url(NETWORK_INTERFACES, nic)?;
    let mut body = subscription.client.get::<Value>(url.clone()).await?;
    let held = Resource::<NetworkInterface>::deserialize(&body).map_err(ProviderError::sdk(PROVIDER, "decode the network interface"))?;
    let settings = held.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, nic))?;
    (held.id.as_deref().is_some_and(|id| is_same(PROVIDER, nic, id))
        && held.location.as_deref().is_some_and(|region| subscription.location().region.as_ref().is_none_or(|selected| is_same(PROVIDER, region, selected)))
        && settings.virtual_machine.and_then(|reference| reference.id).is_some_and(|id| is_same(PROVIDER, &id, &machine.identity.id)))
    .ok_or_else(|| PROVIDER.refuse(nic, "the interface belongs to another region or machine"))?;
    let family = address
        .observed
        .ip
        .map(|ip| match ip {
            IpAddr::V4(_) => "IPv4",
            IpAddr::V6(_) => "IPv6",
        })
        .ok_or_else(|| ProviderError::incomplete(PROVIDER, &address.identity.id))?;
    let candidates = settings
        .ip_configurations
        .iter()
        .enumerate()
        .filter_map(|(index, config)| {
            let properties = config.properties.as_ref()?;
            let matches = !exact || config.id.as_deref().is_some_and(|id| is_same(PROVIDER, id, interface));
            (matches && properties.private_ip_address_version.as_deref().is_some_and(|version| is_same(PROVIDER, version, family))).then_some((index, properties))
        })
        .collect::<Vec<_>>();
    let (index, selected) = match candidates.as_slice() {
        [single] => *single,
        candidates if !exact => candidates
            .iter()
            .copied()
            .filter(|(_, config)| config.primary == Some(true))
            .exactly_one()
            .map_err(|_| PROVIDER.refuse(interface, "select one IP configuration of the same address family"))?,
        _ => return Err(PROVIDER.refuse(interface, "the selected IP configuration does not match the address family")),
    };
    let assigned = selected.public_ip_address.as_ref().and_then(|reference| reference.id.as_deref());
    let same = assigned.is_some_and(|id| is_same(PROVIDER, id, &address.identity.id));
    let change = match (attach, same, assigned, address.observed.assigned.is_empty()) {
        (true, true, _, _) | (false, false, _, true) => return Ok(None),
        (true, false, None, true) => Some(json!({ "id": address.identity.id })),
        (false, true, _, _) => None,
        _ => return Err(PROVIDER.refuse(interface, "the address assignment changed")),
    };
    let fields: &mut Map<String, Value> =
        body.pointer_mut(&format!("/properties/ipConfigurations/{index}/properties")).and_then(Value::as_object_mut).ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
    match change {
        Some(reference) => fields.insert("publicIPAddress".to_owned(), reference),
        None => fields.remove("publicIPAddress"),
    };
    let etag = held.etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, nic))?;
    subscription.client.change("change the public address of the network interface", Method::Put, &url, Some(Revision::Match(&etag)), request, Some(&body)).await
}
fn nic_of(configuration: &str) -> Option<&str> { ResourceId::parse(configuration)?.parent(NETWORK_INTERFACES.name, "ipConfigurations") }
