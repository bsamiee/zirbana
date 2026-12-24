use core::num::NonZero;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use url::Url;

use crate::names::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "IncusMachine", description = "Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing.")]
pub struct Machine {
    pub endpoint: Endpoint,
    pub project: String,
    pub cpus: Option<NonZero<u32>>,
    #[schemars(description = "VM memory limit in bytes.")]
    pub memory_bytes: Option<NonZero<u64>>,
    #[schemars(description = "The image fingerprint or alias.")]
    pub image: Option<String>,
    pub remote: Option<crate::network::Endpoint>,
    pub pool: Option<String>,
    pub network: Option<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "IncusEndpoint")]
pub enum Endpoint {
    Unix(#[serde(deserialize_with = "unix_socket")] PathBuf),
    Https(#[serde(deserialize_with = "https_endpoint")] Url),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unix_socket<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    let path = PathBuf::deserialize(deserializer)?;
    (path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0)).then_some(path).ok_or_else(|| de::Error::custom("Incus Unix socket path must be absolute and contain no NUL character"))
}

fn https_endpoint<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Url, D::Error> {
    let url = Url::deserialize(deserializer)?;
    (url.scheme() == "https" && url.has_host() && !url.cannot_be_a_base())
        .then_some(url)
        .ok_or_else(|| de::Error::custom("Incus HTTPS endpoint must use https, include a host, and support path segments"))
}
