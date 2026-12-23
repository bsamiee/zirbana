use azure_core::http::headers::ETAG;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request, Url};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, NETWORK_API, NetworkInterface, Operation, Reference, Resource, Revision, identified_url, resource_url};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Address, AddressFamily};
use crate::disks::Attachment;
use crate::machines::MachineIdentity;
use crate::machines::azure::{InterfaceReference, Location, OWNER_TAG, create_resource, delete_resource, omitted, owned, owns, recovered, require_region, same_id, submitted, tagged_owner};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Addresses {
    client: Client,
    location: Location,
    resource_group: String,
}

impl Addresses {
    #[must_use]
    pub const fn new(client: Client, location: Location, resource_group: String) -> Self { Self { client, location, resource_group } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => self.client.find(&self.url(id)?).await,
            Lookup::Owner(owner) => self.recover(owner).await,
        }?;
        let Some(held) = found else { return Ok(None) };
        require_region(held.location.as_deref(), &self.location.region)?;
        let id = held.id.as_deref().ok_or_else(|| omitted("public address ARM ID"))?;
        let properties = held.properties.as_ref().ok_or_else(|| omitted("public address properties"))?;
        let immutable = properties.resource_guid.as_deref().ok_or_else(|| omitted("public address resource GUID"))?;
        let ip = properties.ip_address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(Provider::Azure, "decode the public address"))?;
        let gateway = properties.nat_gateway.as_ref().map(|gateway| gateway.id.clone().ok_or_else(|| omitted("public address NAT gateway ID"))).transpose()?;
        let interface = match &properties.ip_configuration {
            Some(configuration) => Some(self.attachment(configuration.id.as_deref().ok_or_else(|| omitted("public address IP configuration ID"))?).await?),
            None => None,
        };
        let assigned = interface.into_iter().chain(gateway.map(|machine| Attachment { machine, interface: None })).collect();
        Ok(Some(Found::new(id, immutable, tagged_owner(&held), properties.provisioning_state == Some(PollerStatus::Succeeded), Address { ip, assigned })))
    }

    pub(crate) async fn create(&self, family: AddressFamily, _machine: Option<MachineIdentity<'_>>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.owned_url(owner)?;
        let version = match family {
            AddressFamily::Ipv4 => "IPv4",
            AddressFamily::Ipv6 => "IPv6",
        };
        match self.recover(owner).await? {
            Some(current)
                if same_id(current.location.as_deref(), Some(&self.location.region))
                    && current.sku.as_ref().is_some_and(|sku| same_id(sku.name.as_deref(), Some("Standard")) && same_id(sku.tier.as_deref(), Some("Regional")))
                    && current.properties.as_ref().is_some_and(|properties| same_id(properties.version.as_deref(), Some(version)) && same_id(properties.method.as_deref(), Some("Static"))) =>
                Ok(recovered(&url)),
            Some(_) =>
                Err(ProviderError::sdk(Provider::Azure, "reserve the Azure public address")(format!("{} already has a different location, address family, SKU or allocation method", url.path()))),
            None => {
                let settings = json!({
                    "location": self.location.region,
                    "tags": { (OWNER_TAG): owner },
                    "sku": { "name": "Standard", "tier": "Regional" },
                    "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" }
                });
                create_resource(&self.client, &url, &settings, owner).await
            }
        }
    }

    pub(crate) async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Azure, "assign the Azure public address");
        let id = self.interface(machine, interface, true).await?;
        let change = self.interface_change(&id, address).await?;
        let configurations = change.interface.properties.as_ref().map_or(&[][..], |properties| properties.ip_configurations.as_slice());
        let (index, selected) =
            configurations.iter().enumerate().exactly_one().map_err(|_| ProviderError::configuration(Provider::Azure, &id, "the network interface needs a single IP configuration"))?;
        let settings = selected.properties.as_ref().ok_or_else(|| error(format!("{id} omitted its IP configuration")))?;
        match settings.public_ip_address.as_ref().and_then(|current| current.id.as_deref()) {
            Some(current) if current.eq_ignore_ascii_case(&address.id) => Ok(Submitted::unchanged(&address.id)),
            Some(current) => Err(error(format!("{id} already uses {current}"))),
            None => {
                let reserved = change.address.properties.as_ref().filter(|properties| properties.ip_configuration.is_none() && properties.nat_gateway.is_none());
                let version = reserved.and_then(|properties| properties.version.as_deref());
                (version.is_some()
                    && same_id(version, settings.private_ip_address_version.as_deref())
                    && change.address.location.is_some()
                    && same_id(change.address.location.as_deref(), change.interface.location.as_deref()))
                .ok_or_else(|| error(format!("{} must match the interface's region and address family and be unassigned", address.id)))?;
                self.replace(address, &change, index, Some(json!({ "id": address.id })), request).await
            }
        }
    }

    pub(crate) async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = self.interface(machine, interface, false).await?;
        let change = self.interface_change(&id, address).await?;
        let configurations = change.interface.properties.as_ref().map_or(&[][..], |properties| properties.ip_configurations.as_slice());
        let selected = configurations.iter().position(|configuration| {
            configuration.properties.as_ref().and_then(|settings| settings.public_ip_address.as_ref()?.id.as_deref()).is_some_and(|held| held.eq_ignore_ascii_case(&address.id))
        });
        match selected {
            Some(index) => self.replace(address, &change, index, None, request).await,
            None => change
                .address
                .properties
                .as_ref()
                .is_some_and(|properties| properties.ip_configuration.is_none() && properties.nat_gateway.is_none())
                .then(|| Submitted::unchanged(&address.id))
                .ok_or_else(|| ProviderError::sdk(Provider::Azure, "unassign the Azure public address")(format!("{id} does not have a configuration for {}", address.id))),
        }
    }

    pub(crate) async fn delete(&self, address: &Identity, owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url(&address.id)?;
        match self.client.find::<Resource<PublicIp>>(&url).await? {
            None => Ok(Submitted::unchanged(&address.id)),
            Some(held) if owns(&url, owner, &held) && held.properties.as_ref().is_some_and(|properties| same_id(properties.resource_guid.as_deref(), Some(&address.immutable))) =>
                delete_resource(&self.client, &address.id, &url, held.etag.as_deref(), request).await,
            Some(_) => Err(ProviderError::configuration(Provider::Azure, &address.id, "the public address has another identity or owner")),
        }
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    async fn recover(&self, owner: Uuid) -> Result<Option<Resource<PublicIp>>, ProviderError> {
        let url = self.owned_url(owner)?;
        let found: Option<Resource<PublicIp>> = self.client.find(&url).await?;
        found
            .map(|found| owns(&url, owner, &found).then_some(found).ok_or_else(|| ProviderError::sdk(Provider::Azure, "recover the Azure public address")(format!("{} has another owner", url.path()))))
            .transpose()
    }

    async fn attachment(&self, configuration: &str) -> Result<Attachment, ProviderError> {
        let interface = configuration
            .rsplit_once('/')
            .and_then(|(parent, _)| parent.rsplit_once('/'))
            .filter(|(_, hierarchy)| hierarchy.eq_ignore_ascii_case("ipConfigurations"))
            .and_then(|(interface, _)| self.interface_url(interface).ok().map(|url| (interface, url)));
        match interface {
            Some((interface, url)) => {
                let held: Resource<NetworkInterface> = self.client.get(url).await?;
                let machine = held.properties.and_then(|properties| properties.virtual_machine).and_then(|machine| machine.id).unwrap_or_else(|| interface.to_owned());
                Ok(Attachment { machine, interface: Some(interface.to_owned()) })
            }
            None => Ok(Attachment { machine: configuration.to_owned(), interface: None }),
        }
    }

    async fn interface(&self, machine: MachineIdentity<'_>, requested: Option<&str>, prefers_primary: bool) -> Result<String, ProviderError> {
        let found = owned(&self.client, &self.location, machine).await?;
        let profile = found
            .properties
            .and_then(|properties| properties.network_profile)
            .ok_or_else(|| ProviderError::configuration(Provider::Azure, machine.id, "the virtual machine has no network profile"))?;
        let interfaces = profile.network_interfaces.iter().filter_map(|interface| interface.id.as_deref().map(|id| (interface, id)));
        let is_primary = |interface: &InterfaceReference| interface.properties.as_ref().is_some_and(|settings| settings.primary == Some(true));
        let is_single = profile.network_interfaces.len() == 1;
        interfaces
            .filter(|(interface, id)| match requested {
                Some(requested) => id.eq_ignore_ascii_case(requested),
                None => is_single || (prefers_primary && is_primary(interface)),
            })
            .exactly_one()
            .map(|(_, id)| id.to_owned())
            .map_err(|_| ProviderError::configuration(Provider::Azure, machine.id, "select the virtual machine network interface by ARM ID"))
    }

    async fn interface_change(&self, interface: &str, address: &Identity) -> Result<InterfaceChange, ProviderError> {
        let url = self.interface_url(interface)?;
        let (response, reserved) = futures::join!(self.client.send(Request::new(url.clone(), Method::Get)), self.client.get::<Resource<PublicIp>>(self.url(&address.id)?));
        let response = response.map_err(ProviderError::sdk(Provider::Azure, "observe the Azure network interface"))?;
        let reserved = reserved?;
        let body: Value = parse(response.body().as_ref()).map_err(ProviderError::sdk(Provider::Azure, "read the Azure network interface"))?;
        let held = Resource::<NetworkInterface>::deserialize(&body).map_err(ProviderError::sdk(Provider::Azure, "decode the Azure network interface"))?;
        same_id(held.id.as_deref(), Some(interface)).ok_or_else(|| ProviderError::sdk(Provider::Azure, "identify the Azure network interface")(interface.to_owned()))?;
        (same_id(reserved.id.as_deref(), Some(&address.id)) && same_id(reserved.properties.as_ref().and_then(|properties| properties.resource_guid.as_deref()), Some(&address.immutable)))
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "identify the Azure public address")(format!("{} differs from its recorded identity", address.id)))?;
        let etag = held
            .etag
            .clone()
            .or_else(|| response.headers().get_optional_str(&ETAG).map(str::to_owned))
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "compare the Azure network interface")(format!("{interface} has no ETag")))?;
        Ok(InterfaceChange { url, body, etag, interface: held, address: reserved })
    }

    async fn replace(&self, address: &Identity, change: &InterfaceChange, index: usize, reference: Option<Value>, request: Uuid) -> Result<Submitted, ProviderError> {
        let mut body = change.body.clone();
        let fields = body
            .pointer_mut(&format!("/properties/ipConfigurations/{index}/properties"))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "read the Azure IP configuration")(format!("{} omitted its properties", change.url.path())))?;
        match reference {
            Some(reference) => fields.insert("publicIPAddress".to_owned(), reference),
            None => fields.remove("publicIPAddress"),
        };
        let response = self.client.mutate("change the Azure public address assignment", Method::Put, &change.url, Some(Revision::Match(&change.etag)), Some(request), Some(&body)).await?;
        submitted(&address.id, &change.url, &change.url, &response, true)
    }

    fn url(&self, id: &str) -> Result<Url, ProviderError> { identified_url(&self.location.subscription, id, "Microsoft.Network", "publicIPAddresses", NETWORK_API) }

    fn interface_url(&self, id: &str) -> Result<Url, ProviderError> { identified_url(&self.location.subscription, id, "Microsoft.Network", "networkInterfaces", NETWORK_API) }

    fn owned_url(&self, owner: Uuid) -> Result<Url, ProviderError> {
        let name = format!("address-{}", owner.simple());
        resource_url(&self.location.subscription, &["resourceGroups", &self.resource_group, "providers", "Microsoft.Network", "publicIPAddresses", &name], NETWORK_API)
    }
}

struct InterfaceChange {
    url: Url,
    body: Value,
    etag: String,
    interface: Resource<NetworkInterface>,
    address: Resource<PublicIp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicIp {
    resource_guid: Option<String>,
    provisioning_state: Option<PollerStatus>,
    pub ip_address: Option<String>,
    ip_configuration: Option<Reference>,
    nat_gateway: Option<Reference>,
    #[serde(rename = "publicIPAddressVersion")]
    version: Option<String>,
    #[serde(rename = "publicIPAllocationMethod")]
    method: Option<String>,
}
