use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::reference::ZoneId;
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DigitaloceanServer", description = "A Droplet size and its optional region, resolved from DigitalOcean's current offerings.")]
pub struct Server {
    #[schemars(description = "The size slug of the Droplet.")]
    pub size: String,
    #[schemars(description = "A region slug. Omit it to discover the size in every offered region.")]
    pub region: Option<String>,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DigitaloceanPostgres", description = "DigitalOcean Managed PostgreSQL in a DigitalOcean region.")]
pub struct Postgres {
    #[schemars(description = "The DigitalOcean region slug.")]
    pub region: String,
    #[schemars(description = "The database plan size slug.")]
    pub size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DigitaloceanSpaces", description = "DigitalOcean Spaces for app object storage in a DigitalOcean region.")]
pub struct Spaces {
    #[schemars(description = "The Spaces region slug.")]
    pub region: String,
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
}
