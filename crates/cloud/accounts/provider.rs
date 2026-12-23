use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::errors::ProviderError;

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
        (self.provider == provider).ok_or_else(|| ProviderError::configuration(provider, self, "the operation belongs to another provider"))?;
        serde_path_to_error::deserialize(&self.receipt).map_err(ProviderError::sdk(provider, "read a recorded operation"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Pending,
    Finished,
    Expired,
}

impl Progress {
    pub(crate) fn of(finished: Result<bool, ProviderError>) -> Result<Self, ProviderError> {
        match finished {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(Self::Expired),
            finished => finished.map(Self::from),
        }
    }
}

impl From<bool> for Progress {
    fn from(finished: bool) -> Self { if finished { Self::Finished } else { Self::Pending } }
}
