use core::{fmt, num::NonZero};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use futures::future::join_all;
use itertools::Itertools;
use oci_spec::image::Arch;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::Provider;
#[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "hostinger"))]
use zirbana_accounts::ProviderError;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "google")]
pub(crate) mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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

    #[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "hostinger"))]
    pub(crate) fn unknown(error: &ProviderError) -> Self { Self { warning: Some(std::error::Report::new(error).to_string()), ..Self::default() } }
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

    pub fn meets(&self, requested: &Self) -> bool {
        let rates = [(requested.iops, self.iops), (requested.throughput, self.throughput)];
        requested.name.eq_ignore_ascii_case(&self.name) && rates.into_iter().all(|(requested, current)| requested.is_none() || requested == current)
    }
}

impl fmt::Display for DiskKind {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rates = [("iops", self.iops), ("throughput", self.throughput)].into_iter().filter_map(|(rate, count)| Some(format!(", {rate} {}", count?)));
        write!(out, "`{}`{}", self.name, rates.format(""))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub(crate) async fn machine_types<Type, Reading>(
    provider: Provider,
    names: impl IntoIterator<Item = [String; 2]>,
    read: impl Fn([String; 2]) -> Reading,
) -> BTreeMap<[String; 2], Result<Type, ProviderError>>
where
    Reading: Future<Output = Result<Option<Type>, ProviderError>>,
{
    let names = names.into_iter().collect::<BTreeSet<_>>();
    let reads = names.into_iter().map(async |name| {
        let listed = read(name.clone()).await.and_then(|listed| listed.ok_or_else(|| provider.refuse(&name[1], "its location lists no such type of machine")));
        (name, listed)
    });
    join_all(reads).await.into_iter().collect()
}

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
