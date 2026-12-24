use core::num::NonZero;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, de};
use url::Url;

use crate::machine::{AssetOption, Offering, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::reference::Kind;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "incus.Machine", description = "Virtual machine in an Incus project. Without `image`, the plan reads its capacity and creates nothing.")]
pub struct Machine {
    pub endpoint: Endpoint,
    pub project: String,
    pub cpus: Option<NonZero<u32>> = None,
    #[schemars(description = "VM memory limit in bytes.")]
    pub memory_bytes: Option<NonZero<u64>> = None,
    #[schemars(description = "The image fingerprint or alias.")]
    pub image: Option<String> = None,
    pub remote: Option<crate::network::Endpoint> = None,
    pub pool: Option<String> = None,
    pub network: Option<String> = None,
    pub profiles: Vec<String> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

impl Machine {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Incus { endpoint: &self.endpoint, project: &self.project } },
            launches: self.image.is_some(),
            private: true,
            assets: &[Kind::Disk, Kind::Snapshot, Kind::Image],
            options: &[AssetOption::StoragePool, AssetOption::Device],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "incus.Endpoint")]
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
