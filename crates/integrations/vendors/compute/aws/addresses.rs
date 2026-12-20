use aws_sdk_ec2::Client;
use aws_sdk_ec2::operation::allocate_address::AllocateAddressOutput;
use aws_sdk_ec2::operation::associate_address::AssociateAddressOutput;
use aws_sdk_ec2::types::{Address, DomainType, ResourceType};
use uuid::Uuid;

use super::request_id;
use super::storage::{attribute, filter, marker, once, unique};
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

pub async fn reserve(client: &Client, identity: Uuid) -> Result<AllocateAddressOutput, VendorsError> {
    client
        .allocate_address()
        .domain(DomainType::Vpc)
        .tag_specifications(marker(ResourceType::ElasticIp, identity))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(sdk(Provider::Aws, "reserve the EC2 Elastic IP"))
}

pub async fn recover(client: &Client, identity: Uuid) -> Result<Option<Address>, VendorsError> {
    let response = client.describe_addresses().filters(filter(identity)).send().await.map_err(sdk(Provider::Aws, "recover the EC2 Elastic IP"))?;
    unique(response.addresses.unwrap_or_default(), &identity.to_string(), "recover the EC2 Elastic IP")
}

pub async fn find(client: &Client, allocation: &str) -> Result<Option<Address>, VendorsError> {
    let lookup = "observe the EC2 Elastic IP";
    let response = client.describe_addresses().filters(attribute("allocation-id", allocation)).send().await.map_err(sdk(Provider::Aws, lookup))?;
    unique(response.addresses.into_iter().flatten().filter(|item| item.allocation_id() == Some(allocation)), allocation, lookup)
}

pub async fn associate(client: &Client, allocation: &str, interface: &str) -> Result<Option<AssociateAddressOutput>, VendorsError> {
    let provider = Provider::Aws;
    let address = find(client, allocation).await?.ok_or_else(|| sdk(provider, "read the EC2 Elastic IP association")(allocation.to_owned()))?;
    match (address.association_id(), address.network_interface_id()) {
        (Some(_), Some(held)) if held == interface => Ok(None),
        (None, None) => client
            .associate_address()
            .allocation_id(allocation)
            .network_interface_id(interface)
            .allow_reassociation(false)
            .send()
            .await
            .map(Some)
            .map_err(sdk(provider, "associate the EC2 Elastic IP")),
        (association, held) => Err(sdk(provider, "associate the EC2 Elastic IP")(format!("{allocation} is already associated as {association:?} with {held:?}"))),
    }
}

pub async fn disassociate(client: &Client, allocation: &str, interface: &str) -> Result<Option<String>, VendorsError> {
    let provider = Provider::Aws;
    let held = find(client, allocation).await?.ok_or_else(|| sdk(provider, "read the EC2 Elastic IP association")(allocation.to_owned()))?;
    match (held.association_id(), held.network_interface_id()) {
        (None, None) => Ok(None),
        (Some(association), Some(held)) if held == interface => {
            let response = client.disassociate_address().association_id(association).send().await.map_err(sdk(provider, "disassociate the EC2 Elastic IP"))?;
            request_id(&response, allocation).map(Some)
        }
        _ => Err(sdk(provider, "disassociate the EC2 Elastic IP")(format!("{allocation} is no longer assigned to {interface}"))),
    }
}
