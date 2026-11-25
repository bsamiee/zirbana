//! Backblaze: a B2 bucket.

use schemars::JsonSchema;
use serde::Deserialize;

/// The variables B2's provider reads its application key from, both together (`terraform-provider-b2@v0.14.1`, `b2/provider.go:93-104`).
pub const CREDENTIAL: &[&[&str]] = &[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]];

/// A bucket of B2 a person named, held as written for Backblaze to refuse (decision 389).
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "BackblazeB2")]
pub struct B2 {
    /// Name of the bucket.
    pub bucket: String,
}
