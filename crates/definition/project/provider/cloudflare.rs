use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::reference::ZoneId;
use crate::schema::{Annotation, builder};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareZone")]
pub struct Zone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Annotation::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.")]
    pub account: Option<String>,
    pub credential: Option<VariableName>,
}
