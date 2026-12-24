use core::fmt;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};

use crate::machines::Size;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Allowance: Scope {
    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        Err(self.provider().refuse(size, Refusal::Unsupported("the provider reports no account quota")))
    }

    async fn reservations(&self, _: &Size, _: Timestamp) -> Result<Vec<Reservation>, ProviderError> { Ok(Vec::new()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota<Count = u64> {
    pub scope: QuotaScope,
    pub name: String,
    pub used: Count,
    pub limit: Count,
    pub required: Count,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Timestamp>,
}

impl Quota<Option<u64>> {
    pub fn complete(self, provider: Provider) -> Result<Quota, ProviderError> {
        let Self { scope, name, used, limit, required, observed } = self;
        match (used, limit, required) {
            (Some(used), Some(limit), Some(required)) => Ok(Quota { scope, name, used, limit, required, observed }),
            _ => {
                let count = |held: Option<u64>| held.map_or_else(|| "unreported".to_owned(), |count| count.to_string());
                let evidence = format!("{name} ({scope}) has usage {}, limit {} and demand {}", count(used), count(limit), count(required));
                Err(ProviderError::sdk(provider, "read a quota")(evidence))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QuotaScope {
    pub account: String,
    pub region: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[display("reservation {id} ({account}) has {available} available in {zone} at {observed}")]
pub struct Reservation {
    pub id: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
    pub observed: Timestamp,
}

impl fmt::Display for Quota {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({}) {}/{} in use", self.name, self.scope, self.used, self.limit)?;
        self.observed.iter().try_for_each(|at| write!(formatter, " at {at}"))?;
        write!(formatter, ", {} required", self.required)
    }
}

impl fmt::Display for QuotaScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.account)?;
        self.region.iter().try_for_each(|region| write!(formatter, "/{region}"))
    }
}
