use core::fmt;

use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub scope: QuotaScope,
    pub name: String,
    pub used: u64,
    pub limit: u64,
    pub required: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QuotaScope {
    pub account: String,
    pub region: Option<String>,
}

impl fmt::Display for QuotaScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.account)?;
        self.region.iter().try_for_each(|region| write!(formatter, "/{region}"))
    }
}
