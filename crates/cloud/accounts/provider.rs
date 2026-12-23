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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Pending,
    Finished,
    Expired,
}

impl Progress {
    pub fn from_operation(finished: Result<bool, ProviderError>) -> Result<Self, ProviderError> {
        match finished {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(Self::Expired),
            finished => finished.map(Self::from),
        }
    }
}

impl From<bool> for Progress {
    fn from(finished: bool) -> Self { if finished { Self::Finished } else { Self::Pending } }
}
