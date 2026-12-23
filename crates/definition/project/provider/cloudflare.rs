use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::reference::ZoneId;
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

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
