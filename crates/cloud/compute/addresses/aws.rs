use aws_sdk_ec2::types::{DomainType, Instance, ResourceType};
use aws_sdk_ec2::{Client, types};
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Address, AddressFamily};
use crate::disks::Attachment;
use crate::machines::MachineIdentity;
use crate::machines::aws::{attribute, is_ready, machine_for, owner_filter, owner_tags, tagged_owner, unique, without_retry};
use crate::resource::{self, Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Addresses {
    client: Client,
    zone: Option<String>,
}

impl Addresses {
    #[must_use]
    pub fn new(config: &SdkConfig, zone: Option<String>) -> Self { Self { client: Client::new(config), zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Address>>, ProviderError> {
        lookup.resolve(async |id| find(&self.client, id).await, async |owner| recover(&self.client, owner).await).await?.map(|address| describe(&address)).transpose()
    }

    pub(crate) async fn create(&self, family: AddressFamily, owner: Uuid) -> Result<Submitted, ProviderError> {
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
            .map(|id| Operation::submitted(id, &created, Effect::Create(owner)))
            .ok_or_else(|| ProviderError::sdk(Provider::Aws, "read the Elastic IP allocation")("the provider omitted the allocation ID").unconfirmed())
    }

    pub(crate) async fn assign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let interface = &self.interface(machine, interface).await?;
        let allocation = address.id.as_str();
        let provider = Provider::Aws;
        let held = find(&self.client, allocation).await?.ok_or_else(|| ProviderError::sdk(provider, "read the EC2 Elastic IP association")(allocation.to_owned()))?;
        match (held.association_id(), held.network_interface_id()) {
            (Some(_), Some(assigned)) if assigned == interface => Ok(Submitted::new(allocation, None)),
            (None, None) => {
                let associate = self.client.associate_address().allocation_id(allocation).network_interface_id(interface).allow_reassociation(false);
                let response = associate.customize().config_override(without_retry()).send().await.map_err(write_error("associate the EC2 Elastic IP"))?;
                Ok(Operation::submitted(allocation, &response, Effect::Assign(interface.clone())))
            }
            (association, assigned) => Err(ProviderError::sdk(provider, "associate the EC2 Elastic IP")(format!("{allocation} is already associated as {association:?} with {assigned:?}"))),
        }
    }

    pub(crate) async fn unassign(&self, address: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let interface = &self.interface(machine, interface).await?;
        let allocation = address.id.as_str();
        let provider = Provider::Aws;
        let held = find(&self.client, allocation).await?.ok_or_else(|| ProviderError::sdk(provider, "read the EC2 Elastic IP association")(allocation.to_owned()))?;
        match (held.association_id(), held.network_interface_id()) {
            (None, None) => Ok(Submitted::new(allocation, None)),
            (Some(association), Some(assigned)) if assigned == interface => {
                let response =
                    self.client.disassociate_address().association_id(association).customize().config_override(without_retry()).send().await.map_err(write_error("disassociate the EC2 Elastic IP"))?;
                Ok(Operation::submitted(allocation, &response, Effect::Unassign))
            }
            _ => Err(ProviderError::sdk(provider, "disassociate the EC2 Elastic IP")(format!("{allocation} is no longer assigned to {interface}"))),
        }
    }

    pub(crate) async fn delete(&self, address: &Identity, _owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let response = self.client.release_address().allocation_id(&address.id).send().await.map_err(write_error("release the Elastic IP"))?;
        Ok(Operation::submitted(&address.id, &response, Effect::Delete))
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.is_finished(operation).await.map(Progress::from) }

    async fn is_finished(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let id = operation.id.as_str();
        let failed = |detail| ProviderError::sdk(Provider::Aws, "observe the Elastic IP operation")(detail);
        match &operation.effect {
            Effect::Create(owner) => match find(&self.client, id).await? {
                Some(address) => is_ready(id, &describe(&address)?, *owner),
                None => Ok(false),
            },
            Effect::Assign(interface) => match find(&self.client, id).await? {
                None => Err(failed(format!("{id} is absent"))),
                Some(address) => match (address.network_interface_id(), address.association_id()) {
                    (Some(actual), association) if actual == interface.as_str() => Ok(association.is_some()),
                    (Some(actual), _) => Err(failed(format!("{id} is associated with {actual}, expected {interface}"))),
                    (None, _) => Ok(false),
                },
            },
            Effect::Unassign => match find(&self.client, id).await? {
                None => Err(failed(format!("{id} is absent"))),
                Some(address) => Ok(address.association_id().is_none() && address.network_interface_id().is_none()),
            },
            Effect::Delete => find(&self.client, id).await.map(|found| found.is_none()),
        }
    }

    async fn interface(&self, machine: MachineIdentity<'_>, requested: Option<&str>) -> Result<String, ProviderError> {
        interface_of(&machine_for(&self.client, self.zone.as_deref(), machine).await?, machine.id, requested)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    id: String,
    request: Option<String>,
    effect: Effect,
}

impl Operation {
    fn submitted(id: &str, response: &impl RequestId, effect: Effect) -> Submitted {
        Submitted::new(id, Some(resource::Operation::ElasticIp(Self { id: id.to_owned(), request: response.request_id().map(str::to_owned), effect })))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Effect {
    Create(Uuid),
    Assign(String),
    Unassign,
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn find(client: &Client, allocation: &str) -> Result<Option<types::Address>, ProviderError> {
    let lookup = "observe the EC2 Elastic IP";
    let response = client.describe_addresses().filters(attribute("allocation-id", allocation)).send().await.map_err(read_error(lookup))?;
    unique(response.addresses.into_iter().flatten().filter(|item| item.allocation_id() == Some(allocation)), allocation, lookup)
}

async fn recover(client: &Client, identity: Uuid) -> Result<Option<types::Address>, ProviderError> {
    let operation = "recover the EC2 Elastic IP";
    let response = client.describe_addresses().filters(owner_filter(identity)).send().await.map_err(read_error(operation))?;
    unique(response.addresses.into_iter().flatten().filter(|item| tagged_owner(item.tags()) == Some(identity)), &identity.to_string(), operation)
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
