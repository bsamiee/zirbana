//! Cloudflare: a zone, and an R2 bucket, each in the one account the token reaches (decision 187).

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana_types::ZoneId;

/// A zone of Cloudflare, by its domain, which Cloudflare refuses at planning where its own grammar does (decision 369).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareZone")]
pub struct Zone {
    /// Identity of this zone: `zone:` and its domain.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: ZoneId,
}

/// A bucket of R2 a person named, held as written for Cloudflare to refuse (decision 389).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareR2")]
pub struct R2 {
    /// Name of the bucket.
    pub bucket: String,
}
