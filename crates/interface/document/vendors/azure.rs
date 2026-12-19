use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const TOKEN: &str = "AZURE_ACCESS_TOKEN";
pub const TENANT: &str = "AZURE_TENANT_ID";
pub const CLIENT: &str = "AZURE_CLIENT_ID";
pub const SECRET: &str = "AZURE_CLIENT_SECRET";
pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN], &[TENANT, CLIENT, SECRET]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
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
}
