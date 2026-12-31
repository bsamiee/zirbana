use core::fmt;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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
    Neon,
    #[display("NetBird")]
    Netbird,
    #[display("OpenBao")]
    OpenBao,
    #[display("RustFS")]
    Rustfs,
    #[display("S3-compatible storage")]
    S3Compatible,
    #[display("SeaweedFS")]
    Seaweedfs,
    Tailscale,
    #[display("{_0}")]
    #[serde(untagged, skip_deserializing)]
    Other(#[serde(skip_deserializing)] &'static str),
}

impl Provider {
    pub fn name(self) -> String { fmt::from_fn(|formatter| self.serialize(formatter)).to_string() }
}

#[derive(Debug, Clone)]
pub enum Login {
    AccessKey { id: String, secret: SecretString },
    ServiceAccount(SecretString),
    Machine,
}
