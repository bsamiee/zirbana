use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const CREDENTIAL: &[&[&str]] = &[&["B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY"]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "BackblazeB2", description = "A bucket of Backblaze B2 a person named, in the region its key's account fixes, held as written for Backblaze to refuse.")]
pub struct B2 {
    #[schemars(description = "Name of the bucket: 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account.")]
    pub bucket: String,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}
