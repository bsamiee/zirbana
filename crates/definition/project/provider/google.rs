use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "GoogleCompute", description = "A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing.")]
pub struct Compute {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: String,
    #[schemars(description = "The Compute Engine zone.")]
    pub zone: String,
    #[schemars(description = "The Compute Engine machine type name.")]
    pub machine_type: String,
    #[schemars(description = "The source image resource path for the boot disk.")]
    pub image: Option<String>,
    #[schemars(description = "An existing network resource path. Omit when a subnetwork identifies its network.")]
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    #[serde(default)]
    pub external_ip: bool,
    #[schemars(description = "Credential variable prefix for Google Cloud.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "GoogleCloudSql", description = "Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable.")]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "Google")]
pub struct Zone {
    pub project: String,
}
