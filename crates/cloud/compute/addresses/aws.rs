use async_trait::async_trait;
use aws_sdk_ec2::types::{DomainType, ResourceType};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Operation, ProviderError};

use super::{Address, AddressFamily, AddressProvider};
use crate::disks::Attachment;
use crate::machines::Instance;
use crate::machines::aws::{Effect, PROVIDER, Region, once, owner_tags, refused, selection, tagged_owner, unique};
use crate::resource::{Lookup, Observation, Submission};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl AddressProvider for Region {
    fn supports_adoption(&self) -> bool { true }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> { self.read_address(lookup).await }

    async fn create(&self, family: AddressFamily, _: Option<&Observation<Instance>>, owner: Uuid) -> Result<Submission, ProviderError> {
        (family == AddressFamily::Ipv4).ok_or_else(|| refused("an Elastic IP", "it is an IPv4 address"))?;
        let request = self.client.allocate_address().domain(DomainType::Vpc).tag_specifications(owner_tags(ResourceType::ElasticIp, owner));
        let created = request.customize().config_override(once()).send().await.map_err(write_error("reserve the Elastic IP"))?;
        let id = created.allocation_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "the reserved Elastic IP").unconfirmed())?;
        Ok(Submission::new(id, Effect::Create.on(id)))
    }

    async fn adopt(&self, address: &Observation<Address>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(&address.identity.id, owner).await }

    async fn assign(&self, address: &Observation<Address>, machine: &Observation<Instance>, interface: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &address.identity.id;
        let interface = interface.ok_or_else(|| refused(&machine.identity.id, "it has no network interface"))?;
        let request = self.client.associate_address().allocation_id(id).network_interface_id(interface).allow_reassociation(false);
        request.customize().config_override(once()).send().await.map_err(write_error("associate the Elastic IP"))?;
        Ok(Some(Effect::Assign(interface.to_owned()).on(id)))
    }

    async fn unassign(&self, address: &Observation<Address>, _: &Observation<Instance>, _: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &address.identity.id;
        let request = self.client.disassociate_address().set_association_id(address.revision.clone());
        request.customize().config_override(once()).send().await.map_err(write_error("disassociate the Elastic IP"))?;
        Ok(Some(Effect::Unassign.on(id)))
    }

    async fn delete(&self, address: &Observation<Address>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &address.identity.id;
        self.client.release_address().allocation_id(id).send().await.map_err(write_error("release the Elastic IP"))?;
        Ok(Some(Effect::Delete.on(id)))
    }
}

impl Region {
    pub(crate) async fn read_address(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> {
        let found = self.client.describe_addresses().filters(selection("allocation-id", lookup)).send().await.map_err(read_error("read the Elastic IP"))?;
        let Some(found) = unique(found.addresses.into_iter().flatten(), lookup)? else { return Ok(None) };
        let id = found.allocation_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, lookup))?;
        let ip = found.public_ip().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Elastic IP"))?;
        let assigned = found.network_interface_id().map(|interface| Attachment { machine: found.instance_id().unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()) });
        let address = Address { ip, assigned: assigned.into_iter().collect(), release_supported: true };
        Ok(Some(Observation { revision: found.association_id.clone(), ..Observation::new(id, id, tagged_owner(found.tags()), ip.is_some(), address) }))
    }
}
