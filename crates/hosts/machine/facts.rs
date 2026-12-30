use core::{fmt, iter, num::NonZero};
use std::{collections::BTreeMap, error::Report, sync::Arc};
use std::{io, path::Path};

use itertools::Itertools;
use oci_spec::image::{Arch, Os};
use procfs_core::PressureRecord;
use schemars::JsonSchema;
use serde::{Serialize, Serializer};
use serde_with::SerializeDisplay;
use uuid::Uuid;

use crate::files::assignments;
use crate::{errors::MachineError, facts::storage::Filesystem, machine::Machine};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(any(target_os = "linux", feature = "ssh"))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(feature = "opentelemetry")]
mod metrics;
pub mod network;
pub mod storage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, JsonSchema)]
#[schemars(with = "Reading<T>")]
pub struct Fact<T>(pub Result<T, Arc<MachineError>>);

#[derive(Debug, Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(rename = "Reading_of_{T}")]
pub enum Reading<T> {
    Measured(T),
    Unavailable(UnavailableReading),
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct UnavailableReading {
    pub error: String,
}

impl<T> Fact<T> {
    fn failure(&self) -> Option<&Arc<MachineError>> { self.0.as_ref().err() }

    fn and_then<U>(&self, read: impl FnOnce(&T) -> Result<U, MachineError>) -> Fact<U> { Fact(self.0.as_ref().map_err(Arc::clone).and_then(|value| read(value).map_err(Arc::new))) }
}

impl<T> From<Result<T, MachineError>> for Fact<T> {
    fn from(result: Result<T, MachineError>) -> Self { Self(result.map_err(Arc::new)) }
}

impl<T: Serialize> Serialize for Fact<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { outcome(&self.0, serializer) }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    #[schemars(with = "String")]
    pub architecture: Arch,
    #[schemars(with = "String")]
    pub operating_system: Os,
    pub kernel: String,
    pub distribution: Fact<Distribution>,
    pub boot_id: Fact<Uuid>,
    pub cpus: Fact<NonZero<u32>>,
    pub memory: Fact<Memory>,
    pub load: Fact<[f32; 3]>,
    pub pressure: BTreeMap<PressureResource, Fact<Pressure>>,
    pub activity: Activity,
}

impl fmt::Display for Host {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cpus.0 {
            Ok(count) => write!(out, "{count} CPUs"),
            Err(error) => write!(out, "CPUs unknown ({})", Report::new(error)),
        }?;
        match &self.memory.0 {
            Ok(memory) => write!(out, " · {} memory", bytesize::ByteSize(memory.total.get())),
            Err(error) => write!(out, " · memory unknown ({})", Report::new(error)),
        }?;
        match &self.activity.filesystems.0 {
            Ok(filesystems) => {
                let usage_percent = |filesystem: &&Filesystem| {
                    let used = filesystem.capacity_bytes.saturating_sub(filesystem.free_bytes);
                    used.saturating_mul(100) / used.saturating_add(filesystem.available_bytes).max(1)
                };
                filesystems
                    .iter()
                    .filter(|filesystem| !filesystem.read_only)
                    .max_by_key(usage_percent)
                    .map_or(Ok(()), |fullest| write!(out, " · {} {}% full", fullest.mount.display(), usage_percent(&fullest)))
            }
            Err(error) => write!(out, " · filesystems unknown ({})", Report::new(error)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub operating_system: Os,
    pub kernel: String,
    pub architecture: Arch,
}

impl Platform {
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        let names = machine.exec(["uname", "-srm"]).await?;
        Self::parse(&String::from_utf8_lossy(&names)).ok_or_else(|| machine.malformed("names of the platform", None))
    }

    fn parse(names: &str) -> Option<Self> {
        let [operating_system, kernel, machine] = names.split_ascii_whitespace().collect_array()?;
        Some(Self { operating_system: Os::from(&*operating_system.to_ascii_lowercase()), kernel: kernel.to_owned(), architecture: architecture(machine) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Distribution {
    pub id: String,
    pub like: Vec<String>,
    pub version: Option<String>,
    pub codename: Option<String>,
    pub name: String,
}

impl Distribution {
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        const FILES: [&str; 2] = ["/etc/os-release", "/usr/lib/os-release"];
        let files = machine.contents::<Vec<u8>>(FILES.map(Path::new)).await?;
        let release = FILES.iter().find_map(|file| files.get(Path::new(file))).ok_or_else(|| machine.malformed("`os-release` file", None))?;
        Self::parse(release).map_err(|source| machine.malformed("`os-release` file", Some(source.into())))
    }

    fn parse(release: &[u8]) -> io::Result<Self> {
        let mut variables = assignments(release)?;
        let mut value = |name: &str| variables.remove(name).filter(|value| !value.is_empty());
        Ok(Self {
            id: value("ID").unwrap_or_else(|| "linux".to_owned()),
            like: value("ID_LIKE").map_or_default(|families| families.split_ascii_whitespace().map(str::to_owned).collect()),
            version: value("VERSION_ID"),
            codename: ["UBUNTU_CODENAME", "DEBIAN_CODENAME", "VERSION_CODENAME"].into_iter().find_map(&mut value),
            name: value("PRETTY_NAME").unwrap_or_else(|| "Linux".to_owned()),
        })
    }

    #[must_use]
    pub fn is_like(&self, id: &str) -> bool { iter::chain([&self.id], &self.like).any(|name| name == id) }
}

impl fmt::Display for Distribution {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str(&self.name) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Memory {
    #[serde(rename = "totalBytes")]
    pub total: NonZero<u64>,
    #[serde(rename = "availableBytes")]
    pub available: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap: Option<Swap>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Swap {
    #[serde(rename = "totalBytes")]
    pub total: NonZero<u64>,
    #[serde(rename = "freeBytes")]
    pub free: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, strum::Display, JsonSchema)]
#[schemars(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum PressureResource {
    Cpu,
    Memory,
    Io,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Pressure {
    #[schemars(with = "BTreeMap<String, f64>")]
    pub some: PressureRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<BTreeMap<String, f64>>")]
    pub full: Option<PressureRecord>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub uptime_seconds: Fact<f64>,
    pub cpu_seconds: Fact<BTreeMap<&'static str, f64>>,
    pub disks: Fact<BTreeMap<String, DiskActivity>>,
    pub interfaces: Fact<BTreeMap<String, InterfaceActivity>>,
    pub filesystems: Fact<Vec<Filesystem>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiskActivity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    pub reads: Option<u64>,
    pub read_bytes: u64,
    pub writes: Option<u64>,
    pub written_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceActivity {
    pub received_bytes: u64,
    pub receive_errors: u64,
    pub sent_bytes: u64,
    pub send_errors: u64,
}

impl Host {
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        match &machine.transport {
            #[cfg(target_os = "macos")]
            crate::machine::Transport::Local => Ok(macos::observe(machine)),
            #[cfg(any(target_os = "linux", feature = "ssh"))]
            _ => linux::observe(machine).await,
        }
    }

    pub fn failures(&self) -> impl Iterator<Item = &Arc<MachineError>> {
        let Self { architecture: _, operating_system: _, kernel: _, distribution, boot_id, cpus, memory, load, pressure, activity } = self;
        let Activity { uptime_seconds, cpu_seconds, disks, interfaces, filesystems } = activity;
        let facts = [
            distribution.failure(),
            boot_id.failure(),
            cpus.failure(),
            memory.failure(),
            load.failure(),
            uptime_seconds.failure(),
            cpu_seconds.failure(),
            disks.failure(),
            interfaces.failure(),
            filesystems.failure(),
        ];
        facts.into_iter().chain(pressure.values().map(Fact::failure)).flatten()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn outcome<T: Serialize, E: core::error::Error, S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> {
    match outcome {
        Ok(value) => Reading::Measured(value),
        Err(error) => Reading::Unavailable(UnavailableReading { error: Report::new(error).to_string() }),
    }
    .serialize(serializer)
}

#[must_use]
pub fn architecture(machine: &str) -> Arch {
    match machine {
        "x86_64" => Arch::Amd64,
        "i386" | "i486" | "i586" | "i686" => Arch::i386,
        "aarch64" => Arch::ARM64,
        "loongarch64" => Arch::LoongArch64,
        arm if arm.starts_with("armv") && arm.ends_with('l') => Arch::ARM,
        native => Arch::from(native),
    }
}
