use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::reference::{Origin, ResourceOptions, ZoneId};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DigitaloceanDroplet", description = "A Droplet size and region. Without `image`, the plan prices the offering and creates nothing.")]
pub struct Droplet {
    #[schemars(description = "The size slug of the Droplet.")]
    pub size: String,
    #[schemars(description = "A region slug. Omit it to discover the size in every offered region. Required with `image`.")]
    pub region: Option<String>,
    #[schemars(description = "An image slug or numeric ID in the region.")]
    pub image: Option<String>,
    #[schemars(description = "VPC UUID. Omit to use the regional default VPC.")]
    pub vpc: Option<String>,
    #[schemars(description = "An existing subnet UUID. Omit when a declared subnet assigns this machine.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subnet: Option<String>,
    #[serde(default)]
    pub ipv6: bool,
    #[schemars(description = "Credential variable prefix for DigitalOcean.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DigitaloceanPostgres", description = "DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.")]
pub struct Postgres {
    #[schemars(description = "The DigitalOcean region slug.")]
    pub region: String,
    #[schemars(description = "The database plan size slug.")]
    pub size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DigitaloceanZone")]
pub struct Zone {
    #[schemars(transform = Annotation::Identity)]
    pub id: ZoneId,
    pub credential: Option<VariableName>,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}
