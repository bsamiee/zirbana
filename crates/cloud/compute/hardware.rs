use core::fmt;
use std::error::Report;

use bytesize::ByteSize;
use itertools::Itertools;
use oci_spec::image::Arch;
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpus: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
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
    pub(crate) fn unknown(error: &zirbana_accounts::ProviderError) -> Self { Self { warning: Some(Report::new(error).to_string()), ..Self::default() } }
}

impl fmt::Display for Hardware {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.vcpus {
            Some(count) => write!(formatter, "{count} vCPUs"),
            None => formatter.write_str("vCPUs unreported"),
        }?;
        match self.memory_bytes {
            Some(bytes) => write!(formatter, ", {} memory", ByteSize::b(bytes).display().iec()),
            None => formatter.write_str(", memory unreported"),
        }?;
        self.gpus.iter().try_for_each(|gpus| write!(formatter, ", {gpus} GPUs"))?;
        if !self.architectures.is_empty() {
            write!(formatter, ", {}", self.architectures.iter().format("/"))?;
        }
        self.warning.iter().try_for_each(|reason| write!(formatter, ", hardware unavailable ({reason})"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "hostinger", feature = "incus"))]
pub(crate) fn architecture(name: &str) -> Arch {
    match name.to_ascii_lowercase().as_str() {
        "x86_64" | "x86-64" | "x64" | "x86_64_mac" => Arch::Amd64,
        "aarch64" | "arm64_mac" => Arch::ARM64,
        "i386" | "i686" => Arch::i386,
        "powerpc64le" => Arch::PowerPC64le,
        name => Arch::from(name),
    }
}
