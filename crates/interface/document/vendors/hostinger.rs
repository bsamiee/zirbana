use core::num::NonZero;

use schemars::JsonSchema;
use serde::Deserialize;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const TOKEN: &str = "HOSTINGER_API_TOKEN";
pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "HostingerVps", description = "A VPS plan in the Hostinger billing catalog.")]
pub struct Vps {
    #[schemars(description = "The billing catalog item ID of the VPS plan.")]
    pub plan: String,
    #[schemars(description = "The VPS data center ID. Omit it to discover every VPS data center the account can see.")]
    pub data_center: Option<NonZero<u64>>,
}
