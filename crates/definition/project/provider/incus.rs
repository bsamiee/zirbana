use core::num::NonZero;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use url::Url;

use crate::local::UserName;
use crate::names::VariableName;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const CLIENT_IDENTITY: &str = "INCUS_CLIENT_IDENTITY";
pub const SERVER_CA: &str = "INCUS_SERVER_CA";
pub const CREDENTIAL: &[&[&str]] = &[&[CLIENT_IDENTITY]];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "IncusMachine", description = "Capacity borrowed from an Incus project.")]
pub struct Machine {
    pub endpoint: Endpoint,
    pub project: String,
    pub cpus: Option<NonZero<u32>>,
    #[schemars(description = "VM memory limit in bytes.")]
    pub memory_bytes: Option<NonZero<u64>>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "IncusEndpoint")]
pub enum Endpoint {
    Unix(#[serde(deserialize_with = "unix_socket")] PathBuf),
    Https(#[serde(deserialize_with = "https_endpoint")] Url),
}

impl Endpoint {
    #[must_use]
    pub const fn credential(&self) -> Option<&'static [&'static [&'static str]]> {
        match self {
            Self::Unix(_) => None,
            Self::Https(_) => Some(CREDENTIAL),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "IncusLaunch", description = "Provision a virtual machine from an Incus image.")]
pub struct Launch {
    #[schemars(description = "The image fingerprint or alias.")]
    pub image: String,
    pub remote: Option<crate::network::Endpoint>,
    pub pool: Option<String>,
    pub network: Option<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub user: UserName,
    #[schemars(description = "Use the guest's private address. Omit for the usual Incus private network.")]
    pub private: Option<bool>,
}

// --- [DECODERS] ------------------------------------------------------------------------

fn unix_socket<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    let path = PathBuf::deserialize(deserializer)?;
    (path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0))
        .then_some(path)
        .ok_or_else(|| de::Error::custom("Incus Unix socket path must be absolute and contain no NUL character"))
}

fn https_endpoint<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Url, D::Error> {
    let url = Url::deserialize(deserializer)?;
    (url.scheme() == "https" && url.has_host() && !url.cannot_be_a_base())
        .then_some(url)
        .ok_or_else(|| de::Error::custom("Incus HTTPS endpoint must use https, include a host, and support path segments"))
}
