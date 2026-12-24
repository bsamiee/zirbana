use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::{UserName, VariableName};
use crate::reference::ZoneId;
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[schemars(description = "Credential variable prefix for Google Cloud.")]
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "GoogleDnsZone")]
pub struct DnsZone {
    #[schemars(description = "Zone domain, serialized as `zone:<domain>`.", transform = Annotation::Identity)]
    pub id: ZoneId,
    pub project: String,
    #[schemars(description = "The managed zone name or ID inside the project.")]
    pub managed_zone: String,
    pub credential: Option<VariableName>,
}
