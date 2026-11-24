//! Backblaze: a B2 bucket.

use schemars::JsonSchema;
use serde::Deserialize;

/// A bucket of B2 a person named, held as written for Backblaze to refuse (decision 389).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "BackblazeB2")]
pub struct B2 {
    /// Name of the bucket.
    pub bucket: String,
}
