use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::reference::{Origin, ResourceOptions, ZoneId};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AzureVirtualMachine", description = "An Azure virtual machine in a subscription and location. Without `image`, the plan prices the offering and creates nothing.")]
pub struct VirtualMachine {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: String,
    #[schemars(description = "The Azure location name.")]
    pub region: String,
    #[schemars(description = "The virtual machine SKU name.")]
    pub size: String,
    #[schemars(description = "A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.")]
    pub zone: Option<String>,
    #[schemars(description = "Resource group for the machine and the objects created with it. Required with `image`.")]
    pub resource_group: Option<String>,
    pub image: Option<Image>,
    #[schemars(description = "The ARM resource ID of an existing network interface. Omit it to create one in the machine's network.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_interface: Option<String>,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AzureVmImage", description = "An Azure image resource ID or a version of a platform image.")]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AzureFlexibleServer", description = "Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable.")]
pub struct FlexibleServer {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: String,
    #[schemars(description = "The Azure location name.")]
    pub region: String,
    #[schemars(description = "The Flexible Server SKU tier.")]
    pub tier: String,
    #[schemars(description = "The Flexible Server SKU name.")]
    pub size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AzureDnsZone")]
pub struct DnsZone {
    #[schemars(description = "Zone domain, serialized as `zone:<domain>`.", transform = Annotation::Identity)]
    pub id: ZoneId,
    pub subscription: String,
    pub resource_group: String,
    pub credential: Option<VariableName>,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AzureBlob", description = "Existing Azure Blob Storage container for remote state.")]
pub struct Blob {
    #[schemars(description = "Storage account name.")]
    pub account: String,
    pub container: String,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName>,
}
