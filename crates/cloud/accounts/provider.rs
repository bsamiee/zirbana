use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Company {
    pub name: &'static str,
    #[serde(skip)]
    pub ignores_case: bool = false,
}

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
    #[display("{}", _0.name)]
    #[serde(untagged, skip_deserializing)]
    Other(&'static Company),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn azure_name(name: &str) -> impl Iterator<Item = char> { name.chars().filter(|character| *character != ' ').map(|character| character.to_ascii_lowercase()) }

#[must_use]
pub fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => azure_name(left).eq(azure_name(right)),
        Provider::Other(Company { ignores_case: true, .. }) => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}
