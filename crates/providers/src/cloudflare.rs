use schemars::JsonSchema;
use serde::Deserialize;
use zirbana_types::{Role, ZoneId};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const TOKEN: &str = "CLOUDFLARE_API_TOKEN";

pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN]];

pub const API: &str = "https://api.cloudflare.com/client/v4";

pub const REGION: &str = "auto";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareZone", description = "A zone of Cloudflare by its domain, in the one account its token reaches, refused at planning where Cloudflare's grammar refuses that domain.")]
pub struct Zone {
    #[schemars(description = "Identity of this zone: `zone:` and its domain.", transform = Role::Identity)]
    pub id: ZoneId,
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareR2", description = "A bucket of Cloudflare R2 a person named, in the one account its token reaches, held as written for Cloudflare to refuse.")]
pub struct R2 {
    #[schemars(description = "Name of the bucket: 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.")]
    pub bucket: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn endpoint(account: &str) -> String { format!("https://{account}.r2.cloudflarestorage.com") }
