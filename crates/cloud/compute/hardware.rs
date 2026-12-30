use core::{fmt, num::NonZero};

use bytesize::ByteSize;
use itertools::Itertools;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, is_same};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "google")]
pub(crate) mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpus: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub architectures: Vec<Arch>,
    #[serde(rename = "hardwareWarning", skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl Hardware {
    #[cfg(any(feature = "aws", feature = "digitalocean", feature = "google", feature = "hostinger"))]
    pub(crate) fn sized(vcpus: Option<impl TryInto<u32>>, mebibytes: Option<impl TryInto<u64>>) -> Self {
        let vcpus = vcpus.and_then(|count| count.try_into().ok()).filter(|&count| count > 0);
        let memory_bytes = mebibytes.and_then(|size| size.try_into().ok()?.checked_mul(bytesize::MIB)).filter(|&bytes| bytes > 0);
        Self { vcpus, memory_bytes, ..Self::default() }
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    pub(crate) fn unknown(error: &zirbana_accounts::ProviderError) -> Self { Self { warning: Some(std::error::Report::new(error).to_string()), ..Self::default() } }
}

impl fmt::Display for Hardware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts = [
            Some(self.vcpus.map_or_else(|| "vCPUs unreported".to_owned(), |count| format!("{count} vCPUs"))),
            Some(self.memory_bytes.map_or_else(|| "memory unreported".to_owned(), |bytes| format!("{} memory", ByteSize::b(bytes)))),
            self.gpus.map(|gpus| format!("{gpus} GPUs")),
            (!self.architectures.is_empty()).then(|| self.architectures.iter().join("/")),
            self.warning.as_ref().map(|reason| format!("hardware unavailable ({reason})")),
        ];
        write!(formatter, "{}", parts.into_iter().flatten().format(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DiskKind {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iops: Option<NonZero<u32>> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput: Option<NonZero<u32>> = None,
}

impl DiskKind {
    #[cfg(any(feature = "azure", feature = "digitalocean", feature = "incus"))]
    pub(crate) const fn has_rates(&self) -> bool { self.iops.is_some() || self.throughput.is_some() }

    #[must_use]
    pub fn meets(&self, provider: Provider, requested: &Self) -> bool {
        let rates = [(requested.iops, self.iops), (requested.throughput, self.throughput)];
        is_same(provider, &requested.name, &self.name) && rates.into_iter().all(|(requested, current)| requested.is_none() || requested == current)
    }
}

impl fmt::Display for DiskKind {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rates = [("iops", self.iops), ("throughput", self.throughput)].into_iter().filter_map(|(rate, count)| Some(format!(", {rate} {}", count?)));
        write!(out, "`{}`{}", self.name, rates.format(""))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "incus"))]
pub(crate) fn architecture(name: &str) -> Arch {
    match name.to_ascii_lowercase().as_str() {
        "x86_64" | "x86-64" | "x64" | "x86_64_mac" => Arch::Amd64,
        "aarch64" | "arm64_mac" => Arch::ARM64,
        "i386" | "i686" => Arch::i386,
        "powerpc64le" => Arch::PowerPC64le,
        name => Arch::from(name),
    }
}
