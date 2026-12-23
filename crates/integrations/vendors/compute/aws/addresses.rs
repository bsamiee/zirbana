use aws_sdk_ec2::Client;
use aws_sdk_ec2::operation::allocate_address::AllocateAddressOutput;
use aws_sdk_ec2::operation::associate_address::AssociateAddressOutput;
use aws_sdk_ec2::types::{Address, DomainType, ResourceType, Tag};
use aws_types::request_id::RequestId;
use uuid::Uuid;

use super::storage::{attribute, filter, marker, once, unique};
use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::errors::{VendorsError, aws_error, aws_mutation, sdk};

pub(super) async fn reserve(client: &Client, identity: Uuid) -> Result<AllocateAddressOutput, VendorsError> {
    client
        .allocate_address()
        .domain(DomainType::Vpc)
        .tag_specifications(marker(ResourceType::ElasticIp, identity))
        .customize()
        .config_override(once())
        .send()
        .await
        .map_err(aws_mutation("reserve the EC2 Elastic IP"))
}

pub(super) async fn recover(client: &Client, identity: Uuid) -> Result<Option<Address>, VendorsError> {
    let operation = "recover the EC2 Elastic IP";
    let token = identity.to_string();
    let response = client.describe_addresses().filters(filter(identity)).send().await.map_err(aws_error(operation))?;
    unique(
        response.addresses.into_iter().flatten().filter(|item| item.tags().iter().find(|tag| tag.key() == Some(ALLOCATION_LABEL)).and_then(Tag::value) == Some(token.as_str())),
        &token,
        operation,
    )
}

pub(super) async fn find(client: &Client, allocation: &str) -> Result<Option<Address>, VendorsError> {
    let lookup = "observe the EC2 Elastic IP";
    let response = client.describe_addresses().filters(attribute("allocation-id", allocation)).send().await.map_err(aws_error(lookup))?;
    unique(response.addresses.into_iter().flatten().filter(|item| item.allocation_id() == Some(allocation)), allocation, lookup)
}

pub(super) async fn associate(client: &Client, allocation: &str, interface: &str) -> Result<Option<AssociateAddressOutput>, VendorsError> {
    let provider = Provider::Aws;
    let address = find(client, allocation).await?.ok_or_else(|| sdk(provider, "read the EC2 Elastic IP association")(allocation.to_owned()))?;
    match (address.association_id(), address.network_interface_id()) {
        (Some(_), Some(held)) if held == interface => Ok(None),
        (None, None) => {
            let associate = client.associate_address().allocation_id(allocation).network_interface_id(interface).allow_reassociation(false);
            associate.customize().config_override(once()).send().await.map(Some).map_err(aws_mutation("associate the EC2 Elastic IP"))
        }
        (association, held) => Err(sdk(provider, "associate the EC2 Elastic IP")(format!("{allocation} is already associated as {association:?} with {held:?}"))),
    }
}

pub(super) async fn disassociate(client: &Client, allocation: &str, interface: &str) -> Result<Option<String>, VendorsError> {
    let provider = Provider::Aws;
    let held = find(client, allocation).await?.ok_or_else(|| sdk(provider, "read the EC2 Elastic IP association")(allocation.to_owned()))?;
    match (held.association_id(), held.network_interface_id()) {
        (None, None) => Ok(None),
        (Some(association), Some(assigned)) if assigned == interface => {
            let response = client.disassociate_address().association_id(association).customize().config_override(once()).send().await.map_err(aws_mutation("disassociate the EC2 Elastic IP"))?;
            Ok(response.request_id().map(str::to_owned))
        }
        _ => Err(sdk(provider, "disassociate the EC2 Elastic IP")(format!("{allocation} is no longer assigned to {interface}"))),
    }
}
