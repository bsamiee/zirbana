use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use futures::future::{join_all, join3};
use oci_spec::image::Arch;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use strum::VariantArray;
use uuid::Uuid;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;

use crate::error::MachineError;

// --- [HOST] ----------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub architecture: Arch,
    pub cpus: u64,
    pub memory_bytes: u64,
    pub available_memory_bytes: Option<u64>,
    pub operating_system: String,
    pub kernel: String,
    #[serde(serialize_with = "evidence")]
    pub boot_id: Result<Uuid, MachineError>,
    #[serde(serialize_with = "pressure")]
    pub pressure: BTreeMap<PressureResource, Result<Pressure, MachineError>>,
}

impl Host {
    pub async fn observe(connection: &Connection) -> Result<Self, MachineError> {
        let ((platform, cpus, memory), boot_id, pressure) = join3(
            join3(Platform::observe(connection), observe_cpus(connection), Memory::observe(connection)),
            observe_boot_id(connection),
            join_all(PressureResource::VARIANTS.iter().map(async |&resource| (resource, resource.observe(connection).await))),
        )
        .await;
        let Platform { architecture, operating_system, kernel } = platform?;
        let Memory { total_bytes, available_bytes } = memory?;
        Ok(Self {
            architecture,
            operating_system,
            kernel,
            cpus: cpus?.get(),
            memory_bytes: total_bytes.get(),
            available_memory_bytes: available_bytes,
            boot_id,
            pressure: pressure.into_iter().collect(),
        })
    }
}

#[derive(Debug)]
pub struct Platform {
    pub architecture: Arch,
    pub operating_system: String,
    pub kernel: String,
}

impl Platform {
    pub async fn observe(connection: &Connection) -> Result<Self, MachineError> {
        let platform = connection.exec(["uname", "-srm"], &[], Privilege::Login).await?;
        let platform = String::from_utf8_lossy_owned(platform);
        let [system, kernel, architecture] = platform.split_ascii_whitespace().next_chunk().map_err(|_| malformed(connection, "kernel platform"))?;
        let architecture = match architecture {
            "x86_64" | "x86-64" => Arch::Amd64,
            "i386" | "i486" | "i586" | "i686" => Arch::i386,
            "aarch64" => Arch::ARM64,
            "aarch64_be" => Arch::ARM64be,
            "armv5l" | "armv6l" | "armv7l" | "armv8l" => Arch::ARM,
            "loongarch64" => Arch::LoongArch64,
            arch => Arch::from(arch),
        };
        Ok(Self { architecture, operating_system: system.to_owned(), kernel: kernel.to_owned() })
    }
}

pub async fn observe_cpus(connection: &Connection) -> Result<NonZero<u64>, MachineError> {
    let stat = read(connection, "/proc/stat").await?;
    let count = stat.lines().filter_map(|line| line.split_ascii_whitespace().next()?.strip_prefix("cpu")).filter(|cpu| !cpu.is_empty() && cpu.bytes().all(|byte| byte.is_ascii_digit())).count() as u64;
    NonZero::new(count).ok_or_else(|| malformed(connection, "online CPU count"))
}

pub async fn observe_boot_id(connection: &Connection) -> Result<Uuid, MachineError> {
    read(connection, "/proc/sys/kernel/random/boot_id").await?.trim_ascii().parse().map_err(|source| MachineError::BootIdentity { host: connection.host().to_owned(), source })
}

#[derive(Debug)]
pub struct Memory {
    pub total_bytes: NonZero<u64>,
    pub available_bytes: Option<u64>,
}

impl Memory {
    pub async fn observe(connection: &Connection) -> Result<Self, MachineError> {
        let report = read(connection, "/proc/meminfo").await?;
        let bytes = |field: &'static str| {
            report
                .lines()
                .find_map(|line| line.strip_prefix(field))
                .map(|reading| {
                    let [number, "kB"] = reading.split_ascii_whitespace().next_chunk().map_err(|_| malformed(connection, field))? else {
                        return Err(malformed(connection, field));
                    };
                    number
                        .parse::<u64>()
                        .map_err(|source| MachineError::Number { host: connection.host().to_owned(), field, source })?
                        .checked_mul(bytesize::KIB)
                        .ok_or_else(|| MachineError::Range { host: connection.host().to_owned(), field })
                })
                .transpose()
        };
        Ok(Self { total_bytes: bytes("MemTotal:")?.and_then(NonZero::new).ok_or_else(|| malformed(connection, "total memory"))?, available_bytes: bytes("MemAvailable:")? })
    }
}

// --- [PRESSURE] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, strum::Display, strum::VariantArray)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum PressureResource {
    Cpu,
    Memory,
    Io,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Pressure {
    pub some: Stall,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<Stall>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stall {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total_microseconds: u64,
}

impl PressureResource {
    pub async fn observe(self, connection: &Connection) -> Result<Pressure, MachineError> {
        let source = read(connection, &format!("/proc/pressure/{self}")).await?;
        let (some, full) = source.lines().filter_map(|line| line.split_once(' ')).fold((None, None), |(some, full), (scope, reading)| match (scope, self) {
            ("some", _) => (Some(stall(reading, connection)), full),
            ("full", Self::Memory | Self::Io) => (some, Some(stall(reading, connection))),
            _ => (some, full),
        });
        Ok(Pressure { some: some.ok_or_else(|| malformed(connection, "partial pressure stall"))??, full: full.transpose()? })
    }
}

fn stall(line: &str, connection: &Connection) -> Result<Stall, MachineError> {
    let fields = line.split_ascii_whitespace().filter_map(|pair| pair.split_once('=')).collect::<BTreeMap<_, _>>();
    let percent = |field| fields.get(field).and_then(|value| value.parse().ok()).filter(|value| (0.0..=100.0).contains(value)).ok_or_else(|| malformed(connection, field));
    Ok(Stall {
        avg10: percent("avg10")?,
        avg60: percent("avg60")?,
        avg300: percent("avg300")?,
        total_microseconds: fields.get("total").and_then(|value| value.parse().ok()).ok_or_else(|| malformed(connection, "pressure stall time"))?,
    })
}

#[derive(Serialize)]
#[serde(untagged)]
enum Evidence<'a, T> {
    Observed(&'a T),
    Unavailable { error: String },
}

impl<'a, T> From<&'a Result<T, MachineError>> for Evidence<'a, T> {
    fn from(observed: &'a Result<T, MachineError>) -> Self {
        match observed {
            Ok(sample) => Self::Observed(sample),
            Err(error) => Self::Unavailable { error: error.to_string() },
        }
    }
}

fn evidence<T: Serialize, S: Serializer>(observed: &Result<T, MachineError>, serializer: S) -> Result<S::Ok, S::Error> { Evidence::from(observed).serialize(serializer) }

fn pressure<S: Serializer>(observed: &BTreeMap<PressureResource, Result<Pressure, MachineError>>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(observed.len()))?;
    observed.iter().try_for_each(|(resource, result)| map.serialize_entry(resource, &Evidence::from(result)))?;
    map.end()
}

// --- [FILESYSTEM] ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Filesystem {
    pub id: u64,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
}

impl Filesystem {
    pub async fn observe(connection: &Connection, path: &Path) -> Result<Self, MachineError> {
        let arguments = ["stat", "-f", "-c", "%i %S %b %f %a", "--"].map(OsStr::new);
        let output = connection.exec(arguments.into_iter().chain([path.as_os_str()]), &[], Privilege::Login).await?;
        let observed = str::from_utf8(&output).ok().and_then(|line| match line.split_ascii_whitespace().next_chunk().ok()? {
            [id, size, blocks, free, available] => {
                let bytes = size.parse::<NonZero<u64>>().ok()?.get();
                Some(Self {
                    id: u64::from_str_radix(id, 16).ok()?,
                    capacity_bytes: bytes.checked_mul(blocks.parse().ok()?)?,
                    free_bytes: bytes.checked_mul(free.parse().ok()?)?,
                    available_bytes: bytes.checked_mul(available.parse().ok()?)?,
                })
            }
        });
        observed.ok_or_else(|| MachineError::Filesystem { host: connection.host().to_owned(), path: path.to_owned() })
    }
}

fn malformed(connection: &Connection, field: &'static str) -> MachineError { MachineError::Reading { host: connection.host().to_owned(), field } }

async fn read(connection: &Connection, path: &str) -> Result<String, MachineError> {
    connection.exec(["cat", "--", path], &[], Privilege::Login).await.map(String::from_utf8_lossy_owned).map_err(MachineError::from)
}
