//! Cloudflare: a zone, and an R2 bucket, each in the one account the token reaches (decision 187).

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana_types::ZoneId;

/// The variable of Cloudflare's API token, the one credential an R2 bucket's S3 key derives from: its id and the SHA-256 of its text.
pub const TOKEN: &str = "CLOUDFLARE_API_TOKEN";

/// Each set of variables Cloudflare's provider reads its credential from, any one complete set serving.
///
/// A token, a global key with its account's email, or a service key (`terraform-provider-cloudflare@v5.29.0`, `internal/provider.go:432-456`).
pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN], &["CLOUDFLARE_API_KEY", "CLOUDFLARE_EMAIL"], &["CLOUDFLARE_API_USER_SERVICE_KEY"]];

/// A zone of Cloudflare, by its domain, which Cloudflare refuses at planning where its own grammar does (decision 369).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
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
