use async_trait::async_trait;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::{self, AccessConfig, access_config, address};
use google_cloud_gax::options::RequestOptionsBuilder;
use uuid::Uuid;
use zirbana_accounts::compute_engine::Location;
use zirbana_accounts::google::optional;
use zirbana_accounts::{Operation, ProviderError};

use super::{Address, AddressFamily, AddressProvider};
use crate::disks::Attachment;
use crate::machines::Instance;
use crate::machines::google::{PROVIDER, Zone, found_as, name_of, refused, submit};
use crate::resource::{Lookup, Observation, Submission, recorded};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl AddressProvider for Zone {
    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        let Some(held) = self.native_address(lookup).await? else { return Ok(None) };
        let ip = held.address.as_deref().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the reserved address"))?;
        let holds = |instance: &model::Instance| {
            instance.network_interfaces.iter().find(|interface| interface.access_configs.iter().any(|config| config.nat_ip == held.address)).and_then(|interface| interface.name.clone())
        };
        let assigned = self.attachments(&held.users, holds).await?;
        let ready = matches!(held.status, Some(address::Status::Reserved | address::Status::InUse));
        let owner = address_owner(held.name.as_deref());
        found_as(held.name, held.id, owner, ready, Address { ip, assigned, release_supported: true }).map(Some)
    }

    async fn create(&self, family: AddressFamily, _: Option<&Observation<Instance>>, owner: Uuid) -> Result<Submission, ProviderError> {
        (family == AddressFamily::Ipv4).ok_or_else(|| refused("an external address", "an external IPv6 range needs a subnet and an endpoint type"))?;
        let region = self.region().await?;
        let name = name_of("resource", Lookup::Owner(owner));
        let body = model::Address::new().set_name(&name).set_address_type(address::AddressType::External).set_ip_version(address::IpVersion::Ipv4);
        let call = self.addresses().await?.insert().set_region(&region).set_body(body);
        let operation = submit!(self, Location::Region(region), call, owner, "reserve the Compute Engine address")?;
        Ok(Submission::new(name, operation))
    }

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (ip, interface) = address.observed.ip.zip(interface).ok_or_else(|| ProviderError::incomplete(PROVIDER, &address.identity.id))?;
        let native = self.native_address(Lookup::Id(&address.identity.id)).await?.ok_or_else(|| refused(&address.identity.id, "it does not exist"))?;
        let identity = found_as(native.name.clone(), native.id, address_owner(native.name.as_deref()), true, ())?;
        recorded(PROVIDER, Some(identity), (&address.identity.id, &address.identity.immutable), address.owner)?;
        native.users.is_empty().ok_or_else(|| refused(&address.identity.id, "it is already attached"))?;
        let tier = native.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from);
        let config = AccessConfig::new().set_type(access_config::Type::OneToOneNat).set_nat_ip(ip.to_string()).set_or_clear_network_tier(tier);
        let call = self.instances().await?.add_access_config().set_zone(&self.name).set_instance(&machine.identity.id).set_network_interface(interface).set_body(config);
        submit!(self, self.location(), call, request, "assign the Compute Engine address").map(Some)
    }

    async fn unassign(&self, address: &Observation<Address>, machine: &Observation<Instance>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ip = address.observed.ip.map(|ip| ip.to_string());
        let native = self.identified(machine).await?;
        let configs = native.network_interfaces.iter().filter(|interface| interface.name == held.interface).flat_map(|interface| &interface.access_configs);
        let config = configs.filter(|config| config.nat_ip == ip).find_map(|config| config.name.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &held.machine))?;
        let call = self.instances().await?.delete_access_config().set_zone(&self.name).set_instance(&held.machine).set_access_config(config);
        submit!(self, self.location(), call.set_network_interface(held.interface.as_deref().unwrap_or_default()), request, "unassign the Compute Engine address").map(Some)
    }

    async fn delete(&self, address: &Observation<Address>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let region = self.region().await?;
        let call = self.addresses().await?.delete().set_region(&region).set_address(&address.identity.id);
        submit!(self, Location::Region(region), call, request, "release the Compute Engine address").map(Some)
    }
}

fn address_owner(name: Option<&str>) -> Option<Uuid> { name?.strip_prefix("resource-")?.parse().ok() }

impl Zone {
    async fn native_address(&self, lookup: Lookup<'_>) -> Result<Option<model::Address>, ProviderError> {
        let answer = self.addresses().await?.get().set_project(&self.project).set_region(self.region().await?).set_address(name_of("resource", lookup)).send().await;
        optional(answer, "read the Compute Engine address")
    }

    async fn addresses(&self) -> Result<client::Addresses, ProviderError> { self.client.open(async |credentials| client::Addresses::builder().with_credentials(credentials).build().await).await }
}
