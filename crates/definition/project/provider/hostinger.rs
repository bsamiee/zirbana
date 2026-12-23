use core::num::NonZero;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::local::UserName;
use crate::names::VariableName;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const TOKEN: &str = "HOSTINGER_API_TOKEN";
pub const CREDENTIAL: &[&[&str]] = &[&[TOKEN]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "HostingerVps", description = "A VPS plan in the Hostinger billing catalog.")]
pub struct Vps {
    #[schemars(description = "The billing catalog item ID of the VPS plan.")]
    pub plan: String,
    #[schemars(description = "The VPS data center ID. Omit it to discover every VPS data center the account can see.")]
    pub data_center: Option<NonZero<u64>>,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "HostingerLaunch", description = "Order and set up a prepaid VPS in the selected data center.")]
pub struct Launch {
    #[schemars(description = "The catalog price item ID including the selected currency and prepaid term.")]
    pub price: String,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>>,
    pub post_install_script: Option<NonZero<u64>>,
    #[serde(default)]
    pub user: UserName,
}
