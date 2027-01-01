use core::{fmt, iter};
use std::collections::BTreeMap;
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::errors::{ProviderError, Refusal};
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("{name} ({scope}) {used}/{limit} in use at {observed}, {required} required{}", fmt::from_fn(|out| reservations.iter().try_for_each(|slots| write!(out, ", {slots}"))))]
pub struct Quota {
    pub scope: QuotaScope,
    pub name: String,
    pub used: u64,
    pub limit: u64,
    pub required: u64,
    #[schemars(with = "String")]
    pub observed: Timestamp,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "Reservations with free slots, which an order takes before it takes from the quota.")]
    pub reservations: Vec<Reservation>,
}

impl Quota {
    pub const fn remaining(&self) -> u64 { self.limit.saturating_sub(self.used) }
    pub fn is_exceeded(&self) -> bool { self.headroom() == Some(0) }

    pub fn slots(&self) -> u64 { self.reservations.iter().map(|slots| u64::from(slots.available)).sum() }
    pub fn headroom(&self) -> Option<u64> { self.remaining().checked_div(self.required).map(|orders| orders.saturating_add(self.slots())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("reservation {id} ({account}) has {available} available in {zone} at {observed}")]
pub struct Reservation {
    pub id: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
    #[schemars(with = "String")]
    pub observed: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{provider} {account}{}", region.as_ref().map_or_default(|region| format!("/{region}")))]
pub struct QuotaScope {
    pub provider: Provider,
    pub account: String,
    pub region: Option<String>,
}

impl QuotaScope {
    pub fn quota(&self, name: &str, ServiceLimit { value, used }: ServiceLimit, required: Option<u64>, observed: Timestamp) -> Result<Quota, ProviderError> {
        let (Some(used), Some(limit), Some(required)) = (used, value, required) else {
            let [usage, ceiling, demand] = [used, value, required].map(|count| count.map_or_else(|| "unreported".to_owned(), |count| count.to_string()));
            let refusal = Refusal::Unsupported("one of them is unreported");
            return Err(self.provider.refuse(format_args!("the quota {name} ({self}) with usage {usage}, limit {ceiling} and demand {demand}"), refusal));
        };
        Ok(Quota { scope: self.clone(), name: name.to_owned(), used, limit, required, observed, reservations: Vec::new() })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ServiceLimit {
    pub value: Option<u64>,
    pub used: Option<u64> = None,
}

#[derive(Debug, Clone)]
pub struct ServiceLimits {
    pub scope: QuotaScope,
    pub limits: Arc<BTreeMap<String, ServiceLimit>>,
    pub observed: Timestamp,
}

impl ServiceLimits {
    pub fn find(&self, name: &str, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
        let (name, limit) = self.listed(name)?;
        Some(self.scope.quota(name, limit, required, self.observed))
    }

    pub fn quota(&self, name: &str, required: Option<u64>) -> Result<Quota, ProviderError> {
        self.find(name, required).unwrap_or_else(|| self.scope.quota(name, ServiceLimit { value: None, .. }, required, self.observed))
    }

    pub fn count(&self, name: &str, holder: Option<&str>, used: Option<u64>, required: Option<u64>) -> Result<Quota, ProviderError> {
        let (name, value) = self.listed(name).map_or((name, None), |(name, limit)| (name, limit.value));
        self.scope.quota(&iter::once(name).chain(holder).join(" "), ServiceLimit { value, used }, required, self.observed)
    }

    fn listed(&self, name: &str) -> Option<(&str, ServiceLimit)> {
        let (listed, limit) = self.limits.get_key_value(name).or_else(|| self.limits.iter().find(|(listed, _)| listed.eq_ignore_ascii_case(name)))?;
        Some((listed, *limit))
    }
}
