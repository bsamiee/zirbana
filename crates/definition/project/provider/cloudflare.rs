use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::reference::{Origin, ResourceOptions, ZoneId};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareTunnel", description = "Publish the route through a Cloudflare tunnel.")]
pub struct Tunnel {
    #[schemars(description = "Enable Cloudflare caching where the origin's response permits it.")]
    #[serde(default)]
    pub cache: bool,
    #[schemars(description = "Credential prefix for the account managing this tunnel.")]
    pub credential: Option<VariableName>,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareZone")]
pub struct Zone {
    #[schemars(description = "Zone domain, serialized as `zone:<domain>`.", transform = Annotation::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.")]
    pub account: Option<String>,
    pub credential: Option<VariableName>,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}
