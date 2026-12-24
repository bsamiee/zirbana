use core::num::NonZero;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "HostingerVps", description = "A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.")]
pub struct Vps {
    #[schemars(description = "The billing catalog item ID of the VPS plan.")]
    pub plan: String,
    #[schemars(description = "The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.")]
    pub data_center: Option<NonZero<u64>>,
    pub order: Option<Order>,
    #[schemars(description = "Credential variable prefix for Hostinger.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "HostingerOrder", description = "Purchase and set up a prepaid VPS in the selected data center.")]
pub struct Order {
    #[schemars(description = "The catalog price item ID including the selected currency and prepaid term.")]
    pub price: String,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>>,
    pub post_install_script: Option<NonZero<u64>>,
}
