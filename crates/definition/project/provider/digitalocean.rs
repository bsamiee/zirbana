use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const CREDENTIAL: &[&[&str]] = &[&["DIGITALOCEAN_TOKEN"], &["DIGITALOCEAN_ACCESS_TOKEN"]];

pub const SPACES_KEY: &str = "SPACES_KEY";
pub const SPACES_SECRET: &str = "SPACES_SECRET";
pub const SPACES_CREDENTIAL: &[&[&str]] = &[&[SPACES_KEY, SPACES_SECRET]];

// --- [MODELS] --------------------------------------------------------------------------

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
