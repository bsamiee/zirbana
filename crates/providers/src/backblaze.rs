use schemars::JsonSchema;
use serde::Deserialize;

pub const CREDENTIAL: &[&[&str]] = &[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]];

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A bucket of B2 a person named, held as written for Backblaze to refuse (decision 389).")]
#[serde(deny_unknown_fields)]
#[schemars(rename = "BackblazeB2")]
pub struct B2 {
    #[schemars(description = "Name of the bucket.")]
    pub bucket: String,
}
