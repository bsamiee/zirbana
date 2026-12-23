use core::array;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use oci_spec::image::{Arch, Os};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{DurationMicroSeconds, SerializeDisplay};
use uuid::Uuid;
use zirbana_ssh::connection::Connection;

use crate::errors::{Evidence, MachineError};
use crate::probe;

// --- [HOST] ----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub architecture: Arch,
    pub operating_system: Os,
    pub kernel: String,
    pub distribution: Evidence<Distribution>,
    pub boot_id: Evidence<Uuid>,
    pub cpus: Evidence<NonZero<u32>>,
    pub memory: Evidence<Memory>,
    pub load: Evidence<[f64; 3]>,
    pub pressure: BTreeMap<PressureResource, Evidence<Pressure>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Distribution {
    #[serde(rename(deserialize = "ID"))]
    pub id: Option<String>,
    #[serde(rename(deserialize = "VERSION_ID"))]
    pub version: Option<String>,
    #[serde(rename(deserialize = "PRETTY_NAME"))]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    #[serde(rename(serialize = "totalBytes", deserialize = "MemTotal"))]
    pub total: NonZero<u64>,
    #[serde(rename(serialize = "availableBytes", deserialize = "MemAvailable"))]
    pub available: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum PressureResource {
    Cpu,
    Memory,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub some: Stall,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<Stall>,
}

#[serde_with::serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Stall {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    #[serde_as(as = "DurationMicroSeconds")]
    #[serde(rename(serialize = "totalMicroseconds"))]
    pub total: Duration,
}

// --- [OBSERVATION] ---------------------------------------------------------------------

const RELEASE: &str = "/etc/os-release";
const VENDOR_RELEASE: &str = "/usr/lib/os-release";
const SOURCES: [&str; 8] = [RELEASE, "/proc/sys/kernel/random/boot_id", "/proc/stat", "/proc/meminfo", "/proc/loadavg", "/proc/pressure/cpu", "/proc/pressure/memory", "/proc/pressure/io"];

impl Host {
    #[must_use]
    pub fn local() -> Self {
        let native = rustix::system::uname();
        let [host, operating_system, kernel, machine] = [native.nodename(), native.sysname(), native.release(), native.machine()].map(|name| name.to_string_lossy());
        let platform = platform([&operating_system, &kernel, &machine]);
        cfg_select! {
            target_os = "linux" => {
                Self::linux(
                    &host,
                    platform,
                    SOURCES.map(|source| match fs_err::read_to_string(source) {
                        Err(error) if source == RELEASE && error.kind() == std::io::ErrorKind::NotFound => {
                            fs_err::read_to_string(VENDOR_RELEASE).map_err(unreadable(&host, VENDOR_RELEASE))
                        }
                        result => result.map_err(unreadable(&host, source)),
                    }),
                )
            }
            target_os = "macos" => Self::macos(&host, platform),
        }
    }

    pub async fn observe(connection: &Connection) -> Result<Self, MachineError> {
        let commands: [_; SOURCES.len() + 1] = array::from_fn(|index| match SOURCES.get(index).copied() {
            Some(RELEASE) => format!("test -e {RELEASE} || exec cat {VENDOR_RELEASE}; exec cat {RELEASE}"),
            Some(source) => format!("cat {source}"),
            None => "uname -srm".to_owned(),
        });
        let mut outputs = probe::batch(connection, commands.each_ref().map(String::as_str), [""; 0]).await?.into_iter();
        let [readings @ .., names] = commands.map(|command| {
            let output = outputs.next().ok_or_else(|| MachineError::reading(connection, command.as_str()))?.require_success(connection.host(), || command.clone())?;
            String::from_utf8(output.stdout).map_err(|source| MachineError::decoding(connection, command, source))
        });
        let names = names?;
        let names = names.split_ascii_whitespace().next_chunk().map_err(|_| MachineError::reading(connection, "kernel platform"))?;
        Ok(Self::linux(connection.host(), platform(names), readings))
    }

    fn linux(
        host: &str,
        (operating_system, kernel, architecture): (Os, String, Arch),
        [release, boot, stat, meminfo, loadavg, cpu, memory, io]: [Result<String, MachineError>; SOURCES.len()],
    ) -> Self {
        Self {
            architecture,
            operating_system,
            kernel,
            distribution: decode(host, "distribution", release, |text| {
                Some(shlex::split(text)?.into_iter().filter_map(|word| word.split_once('=').map(|(name, value)| (name.to_owned(), value.to_owned()))).collect())
            }),
            boot_id: decode(host, "boot identity", boot, |text| Some(text.trim_ascii().into())),
            cpus: decode(host, "online CPU count", stat, |text| {
                Some(
                    text.lines()
                        .filter(|line| line.strip_prefix("cpu").and_then(|rest| rest.split_once(' ')).is_some_and(|(index, _)| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())))
                        .count()
                        .into(),
                )
            }),
            memory: decode(host, "memory", meminfo, |text| Some(text.lines().filter_map(|line| line.split_once(':')).map(|(name, amount)| (name, bytes(amount.trim_ascii()))).collect())),
            load: decode(host, "load average", loadavg, |text| Some(text.split_ascii_whitespace().take(3).map(scalar).collect())),
            pressure: [(PressureResource::Cpu, cpu), (PressureResource::Memory, memory), (PressureResource::Io, io)]
                .map(|(resource, report)| (resource, decode(host, &format!("{resource} pressure"), report, |text| Some(stalls(resource, text)))))
                .into(),
        }
    }

    #[cfg(target_os = "macos")]
    fn macos(host: &str, (operating_system, kernel, architecture): (Os, String, Arch)) -> Self {
        use std::{io, thread};

        use sysctl::{Ctl, Sysctl};
        use sysinfo::{LoadAvg, MemoryRefreshKind, RefreshKind, System};

        Self {
            architecture,
            operating_system,
            kernel,
            distribution: System::os_version()
                .and_then(|version| Ok(Distribution { id: Some(System::distribution_id()), version: Some(version), name: Some(System::long_os_version()?) }))
                .map_err(unreadable(host, "distribution"))
                .into(),
            boot_id: decode(host, "boot identity", Ctl::new("kern.bootsessionuuid").and_then(|control| control.value_string()).map_err(unreadable(host, "boot identity")), |text| Some(text.into())),
            cpus: thread::available_parallelism().and_then(|count| NonZero::try_from(count).map_err(io::Error::other)).map_err(unreadable(host, "online CPU count")).into(),
            memory: System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()))
                .map_err(unreadable(host, "memory"))
                .and_then(|system| {
                    NonZero::new(system.total_memory())
                        .map(|total| Memory { total, available: Some(system.available_memory()).filter(|&available| available > 0) })
                        .ok_or_else(|| MachineError::Reading { host: host.to_owned(), field: "memory".to_owned(), source: None })
                })
                .into(),
            load: System::load_average().map(|LoadAvg { one, five, fifteen }| [one, five, fifteen]).map_err(unreadable(host, "load average")).into(),
            pressure: BTreeMap::new(),
        }
    }
}

fn unreadable<E: Into<Box<dyn Error + Send + Sync>>>(host: &str, subject: &str) -> impl FnOnce(E) -> MachineError {
    move |source| MachineError::Unavailable { host: host.to_owned(), operation: format!("read {subject}"), source: Some(source.into()) }
}

fn decode<T: DeserializeOwned>(host: &str, field: &str, text: Result<String, MachineError>, shape: impl FnOnce(&str) -> Option<Value>) -> Evidence<T> {
    text.and_then(|text| {
        let reading = |source| MachineError::Reading { host: host.to_owned(), field: field.to_owned(), source };
        serde_path_to_error::deserialize(shape(&text).ok_or_else(|| reading(None))?).map_err(|source| reading(Some(Box::new(source))))
    })
    .into()
}

// --- [FORMATS] -------------------------------------------------------------------------

fn platform([operating_system, kernel, machine]: [&str; 3]) -> (Os, String, Arch) {
    let architecture = match machine {
        "x86_64" => Arch::Amd64,
        "i386" | "i486" | "i586" | "i686" => Arch::i386,
        "aarch64" => Arch::ARM64,
        "aarch64_be" => Arch::ARM64be,
        "loongarch64" => Arch::LoongArch64,
        arm if arm.starts_with("armv") && arm.ends_with('l') => Arch::ARM,
        arm if arm == "armbe" || (arm.starts_with("armv") && arm.ends_with('b')) => Arch::ARMbe,
        native => Arch::from(native),
    };
    (Os::from(&*operating_system.to_ascii_lowercase()), kernel.to_owned(), architecture)
}

fn stalls(resource: PressureResource, report: &str) -> Value {
    let stall = |fields: &str| fields.split_ascii_whitespace().filter_map(|field| field.split_once('=')).map(|(name, amount)| (name, scalar(amount))).collect::<Value>();
    report.lines().filter_map(|line| line.split_once(' ')).filter(|&(scope, _)| (resource, scope) != (PressureResource::Cpu, "full")).map(|(scope, fields)| (scope, stall(fields))).collect()
}

fn bytes(amount: &str) -> Value { amount.strip_suffix(" kB").and_then(|count| count.parse::<u64>().ok()?.checked_mul(bytesize::KIB)).map_or_else(|| amount.into(), Value::from) }

fn scalar(text: &str) -> Value { text.parse().unwrap_or_else(|_| text.into()) }
