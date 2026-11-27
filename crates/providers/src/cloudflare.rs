use schemars::JsonSchema;
use serde::Deserialize;
use zirbana_types::ZoneId;

pub const TOKEN: &str = "CLOUDFLARE_API_TOKEN";

pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN], &["CLOUDFLARE_API_KEY", "CLOUDFLARE_EMAIL"], &["CLOUDFLARE_API_USER_SERVICE_KEY"]];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A zone of Cloudflare, by its domain, which Cloudflare refuses at planning where its own grammar does (decision 369).")]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareZone")]
pub struct Zone {
    #[schemars(description = "Identity of this zone: `zone:` and its domain.")]
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: ZoneId,
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A bucket of R2 a person named, held as written for Cloudflare to refuse (decision 389).")]
#[serde(deny_unknown_fields)]
#[schemars(rename = "CloudflareR2")]
pub struct R2 {
    #[schemars(description = "Name of the bucket.")]
    pub bucket: String,
}
