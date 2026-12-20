use core::num::NonZero;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::local::UserName;
use crate::names::VariableName;

pub const CLIENT_IDENTITY: &str = "INCUS_CLIENT_IDENTITY";
pub const SERVER_CA: &str = "INCUS_SERVER_CA";
pub const CREDENTIAL: &[&[&str]] = &[&[CLIENT_IDENTITY]];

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
    Unix(PathBuf),
    Https(#[schemars(with = "String")] Url),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "IncusLaunch", description = "Provision a virtual machine from an Incus image.")]
pub struct Launch {
    #[schemars(description = "The image fingerprint or alias.")]
    pub image: String,
    #[schemars(with = "Option<String>")]
    pub remote: Option<Url>,
    pub pool: Option<String>,
    pub network: Option<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub user: UserName,
    #[schemars(description = "Use the guest's private address. Omit for the usual Incus private network.")]
    pub private: Option<bool>,
}
