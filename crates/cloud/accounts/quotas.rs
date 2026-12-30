use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("{name} ({scope}) {used}/{limit} in use at {observed}, {required} required")]
pub struct Quota {
    pub scope: QuotaScope,
    pub name: String,
    pub used: u64,
    pub limit: u64,
    pub required: u64,
    #[schemars(with = "String")]
    pub observed: Timestamp,
    #[serde(default)]
    pub counts_reservations: bool,
}

impl Quota {
    #[must_use]
    pub const fn remaining(&self) -> u64 { self.limit.saturating_sub(self.used) }

    #[must_use]
    pub const fn is_exceeded(&self) -> bool { self.required > self.remaining() }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{provider} {account}{}", region.as_ref().map_or_default(|region| format!("/{region}")))]
pub struct QuotaScope {
    pub provider: Provider,
    pub account: String,
    pub region: Option<String>,
}

impl QuotaScope {
    pub fn quota(&self, name: &str, used: Option<u64>, limit: Option<u64>, required: Option<u64>, observed: Timestamp) -> Result<Quota, ProviderError> {
        let (Some(used), Some(limit), Some(required)) = (used, limit, required) else {
            let [usage, ceiling, demand] = [used, limit, required].map(|count| count.map_or_else(|| "unreported".to_owned(), |count| count.to_string()));
            return Err(ProviderError::sdk(self.provider, "read a quota")(format!("{name} ({self}) has usage {usage}, limit {ceiling} and demand {demand}")));
        };
        Ok(Quota { scope: self.clone(), name: name.to_owned(), used, limit, required, observed, counts_reservations: false })
    }
}
