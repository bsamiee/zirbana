use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NetworkInterface, Reference, Resource, Revision};
use zirbana_accounts::{Operation, ProviderError};

use super::{Address, AddressFamily, AddressProvider};
use crate::disks::Attachment;
use crate::machines::Instance;
use crate::machines::azure::{PROVIDER, ResourceGroup, ResourceType, refused, tagged_owner};
use crate::resource::{Lookup, Observation, Submission, is_same};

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
        let address = Address { ip, assigned: interface.into_iter().chain(gateway).collect() };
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

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = interface.ok_or_else(|| refused(&machine.identity.id, "it has no network interface"))?;
        self.reassign(id, request, |settings| {
            let previous = settings.insert("publicIPAddress".to_owned(), json!({ "id": address.identity.id }));
            previous.is_none().then_some(true).ok_or_else(|| refused(id, "the network interface has another public address"))
        })
        .await
    }

    async fn unassign(&self, address: &Observation<Address>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = held.interface.as_deref().ok_or_else(|| refused(&held.machine, "a NAT gateway holds the address"))?;
        self.reassign(id, request, |settings| {
            let is_held = settings.get("publicIPAddress").and_then(|used| used.get("id")?.as_str()).is_some_and(|current| is_same(PROVIDER, current, &address.identity.id));
            Ok(is_held && settings.remove("publicIPAddress").is_some())
        })
        .await
    }

    async fn delete(&self, address: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(ResourceType::PUBLIC_ADDRESSES, Method::Delete, address, request, None).await
    }
}

impl ResourceGroup {
    async fn attachment(&self, configuration: String) -> Result<Attachment, ProviderError> {
        let interface =
            configuration.rsplit_once('/').and_then(|(parent, _)| parent.rsplit_once('/')).filter(|(_, kind)| kind.eq_ignore_ascii_case("ipConfigurations")).map(|(interface, _)| interface);
        let url: Option<Url> = interface.and_then(|id| self.url(ResourceType::NETWORK_INTERFACES, Lookup::Id(id)).ok());
        match interface.zip(url) {
            Some((interface, url)) => {
                let held: Resource<NetworkInterface> = self.client.get(url).await?;
                let machine = held.properties.and_then(|properties| properties.virtual_machine?.id).unwrap_or_else(|| interface.to_owned());
                Ok(Attachment { machine, interface: Some(interface.to_owned()) })
            }
            None => Ok(Attachment { machine: configuration, interface: None }),
        }
    }

    async fn reassign(&self, interface: &str, request: Uuid, mut change: impl FnMut(&mut Map<String, Value>) -> Result<bool, ProviderError>) -> Result<Option<Operation>, ProviderError> {
        let url = self.url(ResourceType::NETWORK_INTERFACES, Lookup::Id(interface))?;
        let mut body: Value = self.client.get(url.clone()).await?;
        let etag = body.get("etag").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| ProviderError::incomplete(PROVIDER, interface))?;
        let configurations = body.pointer_mut("/properties/ipConfigurations").and_then(Value::as_array_mut).into_iter().flatten();
        let changed = configurations.filter_map(|held| held.get_mut("properties")?.as_object_mut()).map(&mut change).find(|changed| !matches!(changed, Ok(false))).transpose()?;
        match changed {
            Some(true) => self.client.change("change the public address of the network interface", Method::Put, &url, Some(Revision::Match(&etag)), request, Some(&body)).await,
            _ => Ok(None),
        }
    }
}
