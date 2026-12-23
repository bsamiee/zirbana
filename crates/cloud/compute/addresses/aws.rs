use aws_sdk_ec2::types::{DomainType, Instance, ResourceType};
use aws_sdk_ec2::{Client, types};
use aws_types::SdkConfig;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Address, AddressFamily};
use crate::disks::Attachment;
use crate::machines::MachineIdentity;
use crate::machines::aws::{Effect, Operation, is_ready, machine_for, owner_tags, selection, tagged_owner, unique, without_retry};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Addresses {
    client: Client,
    zone: Option<String>,
}

impl Addresses {
    #[must_use]
    pub fn new(config: &SdkConfig, zone: Option<String>) -> Self { Self { client: Client::new(config), zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> { find(&self.client, lookup).await?.map(|address| describe(&address)).transpose() }

    pub(crate) async fn create(&self, family: AddressFamily, _machine: Option<MachineIdentity<'_>>, owner: Uuid) -> Result<Submitted, ProviderError> {
        (family == AddressFamily::Ipv4).ok_or_else(|| ProviderError::configuration(Provider::Aws, "an Elastic IP", "Elastic IP allocation supplies IPv4"))?;
        let created = self
            .client
            .allocate_address()
            .domain(DomainType::Vpc)
            .tag_specifications(owner_tags(ResourceType::ElasticIp, owner))
            .customize()
            .config_override(without_retry())
            .send()
            .await
            .map_err(write_error("reserve the EC2 Elastic IP"))?;
        created
            .allocation_id()
            .map(|id| Submitted::new(id, Some(Operation::new(id, Effect::Create(owner)))))
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "read the Elastic IP allocation")("the provider omitted the allocation ID").unconfirmed())
    }

    pub(crate) async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let interface = &self.interface(machine, interface).await?;
        let allocation = address.id.as_str();
        let provider = Provider::Aws;
        let held = self.existing(allocation).await?;
        match (held.association_id(), held.network_interface_id()) {
            (Some(_), Some(assigned)) if assigned == interface => Ok(Submitted::unchanged(allocation)),
            (None, None) => {
                let associate = self.client.associate_address().allocation_id(allocation).network_interface_id(interface).allow_reassociation(false);
                associate.customize().config_override(without_retry()).send().await.map_err(write_error("associate the EC2 Elastic IP"))?;
                Ok(Submitted::new(allocation, Some(Operation::new(allocation, Effect::Assign(interface.clone())))))
            }
            (association, assigned) => Err(ProviderError::sdk(provider, "associate the EC2 Elastic IP")(format!("{allocation} is already associated as {association:?} with {assigned:?}"))),
        }
    }

    pub(crate) async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let interface = &self.interface(machine, interface).await?;
        let allocation = address.id.as_str();
        let provider = Provider::Aws;
        let held = self.existing(allocation).await?;
        match (held.association_id(), held.network_interface_id()) {
            (None, None) => Ok(Submitted::unchanged(allocation)),
            (Some(association), Some(assigned)) if assigned == interface => {
                self.client.disassociate_address().association_id(association).customize().config_override(without_retry()).send().await.map_err(write_error("disassociate the EC2 Elastic IP"))?;
                Ok(Submitted::new(allocation, Some(Operation::new(allocation, Effect::Unassign))))
            }
            _ => Err(ProviderError::sdk(provider, "disassociate the EC2 Elastic IP")(format!("{allocation} is no longer assigned to {interface}"))),
        }
    }

    pub(crate) async fn delete(&self, address: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        self.client.release_address().allocation_id(&address.id).send().await.map_err(write_error("release the Elastic IP"))?;
        Ok(Submitted::new(&address.id, Some(Operation::new(&address.id, Effect::Delete))))
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.is_finished(operation).await.map(Progress::from) }

    async fn is_finished(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let id = operation.id.as_str();
        match &operation.effect {
            Effect::Create(owner) => match find(&self.client, Lookup::Id(id)).await? {
                Some(address) => is_ready(id, &describe(&address)?, *owner),
                None => Ok(false),
            },
            Effect::Assign(interface) => {
                let address = self.existing(id).await?;
                match address.network_interface_id() {
                    Some(actual) if actual != interface =>
                        Err(ProviderError::sdk(Provider::Aws, "observe the Elastic IP operation")(format!("{id} is associated with {actual}, expected {interface}"))),
                    held => Ok(held.is_some() && address.association_id().is_some()),
                }
            }
            Effect::Unassign => self.existing(id).await.map(|address| address.association_id().is_none() && address.network_interface_id().is_none()),
            Effect::Delete => find(&self.client, Lookup::Id(id)).await.map(|found| found.is_none()),
            _ => Err(operation.foreign()),
        }
    }

    async fn existing(&self, id: &str) -> Result<types::Address, ProviderError> {
        find(&self.client, Lookup::Id(id)).await?.ok_or_else(|| ProviderError::configuration(Provider::Aws, id, "the Elastic IP does not exist"))
    }

    async fn interface(&self, machine: MachineIdentity<'_>, requested: Option<&str>) -> Result<String, ProviderError> {
        interface_of(&machine_for(&self.client, self.zone.as_deref(), machine).await?, machine.id, requested)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn find(client: &Client, lookup: Lookup<'_>) -> Result<Option<types::Address>, ProviderError> {
    let operation = "observe the EC2 Elastic IP";
    let response = client.describe_addresses().filters(selection("allocation-id", lookup)).send().await.map_err(read_error(operation))?;
    unique(response.addresses.into_iter().flatten(), lookup, operation)
}

fn interface_of(current: &Instance, instance: &str, requested: Option<&str>) -> Result<String, ProviderError> {
    let mut interfaces = current.network_interfaces().iter().filter(|interface| {
        requested.map_or_else(
            || interface.attachment().is_some_and(|attachment| attachment.device_index() == Some(0) && attachment.network_card_index().unwrap_or(0) == 0),
            |id| interface.network_interface_id() == Some(id),
        )
    });
    let first = interfaces.next().and_then(|interface| interface.network_interface_id());
    first.filter(|_| interfaces.next().is_none()).map(str::to_owned).ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the EC2 network interface")(instance.to_owned()))
}

fn describe(native: &types::Address) -> Result<Found<Address>, ProviderError> {
    let id = native.allocation_id().ok_or_else(|| ProviderError::sdk(Provider::Aws, "observe Elastic IP identity")("the provider omitted the allocation ID"))?;
    let ip = native.public_ip().map(str::parse).transpose().map_err(ProviderError::sdk(Provider::Aws, "decode the Elastic IP"))?;
    let assigned = native.network_interface_id().map(|interface| Attachment { machine: native.instance_id().unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()) });
    Ok(Found::new(id, id, tagged_owner(native.tags()), ip.is_some(), Address { ip, assigned: assigned.into_iter().collect() }))
}
