use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contract::builder;
use crate::names::VariableName;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const TOKEN: &str = "CLOUDFLARE_API_TOKEN";

pub const REGION: &str = "auto";
pub const ENDPOINT: &str = "R2_ENDPOINT";
pub const ACCESS_KEY_ID: &str = "R2_ACCESS_KEY_ID";
pub const SECRET_ACCESS_KEY: &str = "R2_SECRET_ACCESS_KEY";
pub const SESSION_TOKEN: &str = "R2_SESSION_TOKEN";
pub const R2_CREDENTIAL: &[&[&str]] = &[&[ACCESS_KEY_ID, SECRET_ACCESS_KEY, ENDPOINT]];

pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareR2", description = "A Cloudflare R2 bucket reached with native S3 credentials.")]
pub struct R2 {
    #[schemars(description = "Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.")]
    pub bucket: String,
    #[schemars(description = "Prefix of the R2 endpoint and credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub enum Edge {
    #[serde(rename = "cloudflare.tunnel")]
    #[schemars(transform = builder(&[]))]
    Tunnel(Tunnel),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tunnel {
    #[schemars(description = "Enable Cloudflare caching where the origin's response permits it.")]
    #[serde(default)]
    pub cache: bool,
    #[schemars(description = "Credential prefix for the account managing this tunnel.")]
    pub credential: Option<VariableName>,
}
