use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::{UserName, VariableName};
use crate::reference::ZoneId;
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AzureVirtualMachine", description = "An Azure virtual machine size in a subscription and location.")]
pub struct VirtualMachine {
    #[schemars(description = "The Azure subscription ID whose restrictions apply.")]
    pub subscription: String,
    #[schemars(description = "The Azure location name to query.")]
    pub region: String,
    #[schemars(description = "The virtual machine SKU name.")]
    pub size: String,
    #[schemars(description = "A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.")]
    pub zone: Option<String>,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AzureLaunch", description = "Provision a virtual machine with a caller-selected image.")]
pub struct Launch {
    pub resource_group: String,
    pub image: Image,
    #[schemars(description = "The ARM resource ID of an existing network interface. Omit it to create one in the machine's network.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_interface: Option<String>,
    #[schemars(description = "Administrator username required by Azure for the VM.")]
    pub user: UserName,
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "AzureVmImage", description = "An Azure image resource ID or a version of a platform image.")]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AzureFlexibleServer", description = "Azure Database for PostgreSQL Flexible Server in a subscription and region.")]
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
    #[schemars(description = "The identity of the zone, including its domain.", transform = Annotation::Identity)]
    pub id: ZoneId,
    pub subscription: String,
    pub resource_group: String,
    pub credential: Option<VariableName>,
}
