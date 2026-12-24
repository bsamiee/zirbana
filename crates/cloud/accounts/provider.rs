use core::fmt;
use core::time::Duration;

use itertools::Itertools;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::errors::{ProviderError, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Provider {
    #[display("AWS")]
    Aws,
    Azure,
    Backblaze,
    Cloudflare,
    #[display("DigitalOcean")]
    Digitalocean,
    Doppler,
    #[display("GitHub")]
    Github,
    #[display("Google Cloud")]
    Google,
    Hostinger,
    Incus,
    #[display("NetBird")]
    Netbird,
    #[display("S3-compatible storage")]
    S3Compatible,
    Tailscale,
}

impl Provider {
    pub fn refuse(self, resource: impl fmt::Display, refusal: impl Into<Refusal>) -> ProviderError {
        ProviderError::Refused { provider: self, resource: resource.to_string(), refusal: refusal.into() }
    }

    pub fn unique<T>(self, resource: impl fmt::Display, found: impl IntoIterator<Item = T>) -> Result<Option<T>, ProviderError> {
        found.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(self, resource))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{provider} operation {receipt}")]
pub struct Operation {
    provider: Provider,
    receipt: serde_json::Value,
}

impl Operation {
    #[must_use]
    pub const fn new(provider: Provider, receipt: serde_json::Value) -> Self { Self { provider, receipt } }

    pub fn receipt<T>(&self, provider: Provider) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        (self.provider == provider).ok_or_else(|| provider.refuse(self, "the operation belongs to another provider"))?;
        serde_path_to_error::deserialize(&self.receipt).map_err(ProviderError::sdk(provider, "read a recorded operation"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Pending { after: Option<Duration> },
    Awaiting(String),
    Failed { reason: String },
    Finished,
    Expired,
}

impl Progress {
    #[must_use]
    pub const fn is_pending(&self) -> bool { matches!(self, Self::Pending { .. }) }
}
