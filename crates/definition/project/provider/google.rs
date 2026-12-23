use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::local::UserName;
use crate::names::VariableName;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SERVICE_ACCOUNT: &str = "GOOGLE_SERVICE_ACCOUNT_JSON";
pub const EXTERNAL_ACCOUNT: &str = "GOOGLE_EXTERNAL_ACCOUNT_JSON";
pub const CREDENTIAL: &[&[&str]] = &[&[SERVICE_ACCOUNT], &[EXTERNAL_ACCOUNT]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "GoogleCompute", description = "A Compute Engine machine type in a Google Cloud project and zone.")]
pub struct Compute {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: String,
    #[schemars(description = "The Compute Engine zone to query.")]
    pub zone: String,
    #[schemars(description = "The Compute Engine machine type name.")]
    pub machine_type: String,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "GoogleLaunch", description = "Provision a Compute Engine instance and boot disk on a selected network.")]
pub struct Launch {
    #[schemars(description = "The source image resource path for the boot disk.")]
    pub image: String,
    #[schemars(description = "An existing network resource path. Omit when a subnetwork identifies its network.")]
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    #[serde(default)]
    pub external_ip: bool,
    #[schemars(description = "The SSH user enrolled through instance metadata.")]
    pub user: UserName,
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "GoogleCloudSql", description = "Cloud SQL for PostgreSQL in a Google Cloud project and region.")]
pub struct CloudSql {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: String,
    #[schemars(description = "The Google Cloud region.")]
    pub region: String,
    #[schemars(description = "The Cloud SQL instance tier.")]
    pub tier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}
