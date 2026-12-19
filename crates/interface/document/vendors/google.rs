use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SERVICE_ACCOUNT: &str = "GOOGLE_SERVICE_ACCOUNT_JSON";
pub const EXTERNAL_ACCOUNT: &str = "GOOGLE_EXTERNAL_ACCOUNT_JSON";
pub const CREDENTIAL: &[&[&str]] = &[&[SERVICE_ACCOUNT], &[EXTERNAL_ACCOUNT]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "GoogleCompute", description = "A Compute Engine machine type in a Google Cloud project and zone.")]
pub struct Compute {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: String,
    #[schemars(description = "The Compute Engine zone to query.")]
    pub zone: String,
    #[schemars(description = "The Compute Engine machine type name.")]
    pub machine_type: String,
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
}
