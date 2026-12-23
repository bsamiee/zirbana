use core::net::IpAddr;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NetworkInterface, Reference, Resource, Revision};
use zirbana_accounts::{Operation, ProviderError};

use super::{Address, AddressFamily, AddressProvider};
use crate::disks::Attachment;
use crate::machines::Instance;
use crate::machines::azure::{PROVIDER, ResourceGroup, ResourceType, refused, tagged_owner};
use crate::resource::{Lookup, Observation, Submission, is_same, recorded};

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

#[async_trait(?Send)]
impl AddressProvider for ResourceGroup {
    fn supports_adoption(&self) -> bool { true }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        let Some((id, native)) = self.find::<PublicIp>(ResourceType::PUBLIC_ADDRESSES, lookup).await? else { return Ok(None) };
        let owner = tagged_owner(&native);
        let missing = || ProviderError::incomplete(PROVIDER, &id);
        let properties = native.properties.ok_or_else(missing)?;
        let ip = properties.ip_address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the public address"))?;
        let interface = match properties.ip_configuration.and_then(|configuration| configuration.id) {
            Some(configuration) => Some(self.attachment(configuration).await?),
            None => None,
        };
        let gateway = properties.nat_gateway.and_then(|gateway| gateway.id).map(|machine| Attachment { machine, interface: None });
        let address = Address { ip, assigned: interface.into_iter().chain(gateway).collect(), release_supported: true };
        let immutable = properties.resource_guid.ok_or_else(missing)?;
        Ok(Some(Observation { revision: native.etag, ..Observation::new(&id, immutable, owner, properties.provisioning_state == Some(PollerStatus::Succeeded), address) }))
    }

    async fn create(&self, family: AddressFamily, _: Option<&Observation<Instance>>, owner: Uuid) -> Result<Submission, ProviderError> {
        let version = match family {
            AddressFamily::Ipv4 => "IPv4",
            AddressFamily::Ipv6 => "IPv6",
        };
        let properties = json!({ "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" });
        self.create_resource(ResourceType::PUBLIC_ADDRESSES, owner, &json!({ "sku": { "name": "Standard", "tier": "Regional" }, "properties": properties })).await
    }

    async fn adopt(&self, address: &Observation<Address>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.mark(ResourceType::PUBLIC_ADDRESSES, &address.identity.id, owner).await?;
        Ok(None)
    }

    fn interface<'machine>(&self, machine: &'machine Observation<Instance>, requested: Option<&'machine str>) -> Result<Option<&'machine str>, ProviderError> {
        match requested {
            Some(requested) if let Some(interface) = nic_of(requested) => super::interface(PROVIDER, machine, Some(interface)).map(|_| Some(requested)),
            _ => super::interface(PROVIDER, machine, requested),
        }
    }

    fn matches_interface(&self, expected: &str, held: &str) -> bool { is_same(PROVIDER, expected, held) || nic_of(held).is_some_and(|interface| is_same(PROVIDER, expected, interface)) }

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let interface = interface.ok_or_else(|| refused(&machine.identity.id, "it has no network interface"))?;
        self.reassign(address, machine, interface, request, true).await
    }

    async fn unassign(&self, address: &Observation<Address>, machine: &Observation<Instance>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let interface = held.interface.as_deref().ok_or_else(|| refused(&held.machine, "a NAT gateway holds the address"))?;
        self.reassign(address, machine, interface, request, false).await
    }

    async fn delete(&self, address: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(ResourceType::PUBLIC_ADDRESSES, Method::Delete, address, request, None).await
    }
}

impl ResourceGroup {
    async fn attachment(&self, configuration: String) -> Result<Attachment, ProviderError> {
        match nic_of(&configuration) {
            Some(interface) => {
                let (interface, held) = self.find::<NetworkInterface>(ResourceType::NETWORK_INTERFACES, Lookup::Id(interface)).await?.ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
                let machine = held.properties.and_then(|properties| properties.virtual_machine?.id).unwrap_or(interface);
                Ok(Attachment { machine, interface: Some(configuration) })
            }
            None => Ok(Attachment { machine: configuration, interface: None }),
        }
    }

    async fn reassign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: &str, request: Uuid, attach: bool) -> Result<Option<Operation>, ProviderError> {
        let nic = nic_of(interface).unwrap_or(interface);
        let exact = !is_same(PROVIDER, interface, nic);
        let url = self.url(ResourceType::NETWORK_INTERFACES, Lookup::Id(nic))?;
        let (response, current) = futures::join!(self.client.get::<Value>(url.clone()), self.read(Lookup::Id(&address.identity.id)));
        let current = recorded(PROVIDER, current?, (&address.identity.id, &address.identity.immutable), address.owner)?;
        let mut body = response?;
        let held = Resource::<NetworkInterface>::deserialize(&body).map_err(ProviderError::sdk(PROVIDER, "decode the network interface"))?;
        let settings = held.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, nic))?;
        (held.id.as_deref().is_some_and(|id| is_same(PROVIDER, nic, id))
            && held.location.as_deref().is_some_and(|region| is_same(PROVIDER, region, &self.location.region))
            && settings.virtual_machine.and_then(|reference| reference.id).is_some_and(|id| is_same(PROVIDER, &id, &machine.identity.id)))
        .ok_or_else(|| refused(nic, "the interface belongs to another region or machine"))?;
        let family = current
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
            candidates if !exact =>
                candidates.iter().copied().filter(|(_, config)| config.primary == Some(true)).exactly_one().map_err(|_| refused(interface, "select one IP configuration of the same address family"))?,
            _ => return Err(refused(interface, "the selected IP configuration does not match the address family")),
        };
        let assigned = selected.public_ip_address.as_ref().and_then(|reference| reference.id.as_deref());
        let same = assigned.is_some_and(|id| is_same(PROVIDER, id, &address.identity.id));
        let change = match (attach, same, assigned, current.observed.assigned.is_empty()) {
            (true, true, _, _) | (false, false, _, true) => return Ok(None),
            (true, false, None, true) => Some(json!({ "id": address.identity.id })),
            (false, true, _, _) => None,
            _ => return Err(refused(interface, "the address assignment changed")),
        };
        let fields: &mut Map<String, Value> =
            body.pointer_mut(&format!("/properties/ipConfigurations/{index}/properties")).and_then(Value::as_object_mut).ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
        match change {
            Some(reference) => fields.insert("publicIPAddress".to_owned(), reference),
            None => fields.remove("publicIPAddress"),
        };
        let etag = held.etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, nic))?;
        self.client.change("change the public address of the network interface", Method::Put, &url, Some(Revision::Match(&etag)), request, Some(&body)).await
    }
}

fn nic_of(configuration: &str) -> Option<&str> {
    let ((interface, kind), label) = configuration.rsplit_once('/').and_then(|(parent, label)| Some((parent.rsplit_once('/')?, label)))?;
    let (collection, _) = interface.rsplit_once('/')?;
    let (_, resource) = collection.rsplit_once('/')?;
    (resource.eq_ignore_ascii_case(ResourceType::NETWORK_INTERFACES.name) && kind.eq_ignore_ascii_case("ipConfigurations") && !label.is_empty()).then_some(interface)
}
