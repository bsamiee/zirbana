use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use oci_spec::image::{Arch, Os};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DurationMicroSeconds, SerializeDisplay};
use uuid::Uuid;

use crate::errors::MachineError;
use crate::machine::Machine;

#[cfg(any(target_os = "linux", feature = "ssh"))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
pub mod network;
pub mod storage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Fact<T>(pub Result<T, Arc<MachineError>>);

impl<T> From<Result<T, MachineError>> for Fact<T> {
    fn from(result: Result<T, MachineError>) -> Self { Self(result.map_err(Arc::new)) }
}

impl<T: Serialize> Serialize for Fact<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Unavailable {
            error: String,
        }
        match &self.0 {
            Ok(value) => value.serialize(serializer),
            Err(error) => Unavailable { error: Report::new(error.as_ref()).to_string() }.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub architecture: Arch,
    pub operating_system: Os,
    pub kernel: String,
    pub distribution: Fact<Distribution>,
    pub boot_id: Fact<Uuid>,
    pub cpus: Fact<NonZero<u32>>,
    pub memory: Fact<Memory>,
    pub load: Fact<[f64; 3]>,
    pub pressure: BTreeMap<PressureResource, Fact<Pressure>>,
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

impl Host {
    #[must_use]
    pub fn local() -> Self {
        let native = rustix::system::uname();
        let [host, operating_system, kernel, machine] = [native.nodename(), native.sysname(), native.release(), native.machine()].map(|name| name.to_string_lossy());
        let platform = platform([&operating_system, &kernel, &machine]);
        cfg_select! {
            target_os = "linux" => linux::local(&host, platform),
            target_os = "macos" => macos::local(&host, platform),
        }
    }

    #[cfg_attr(not(feature = "ssh"), expect(clippy::unused_async, reason = "The `ssh` feature awaits a connection here"))]
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        match machine {
            Machine::Local => Ok(Self::local()),
            #[cfg(feature = "ssh")]
            Machine::Ssh(_) => linux::remote(machine).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn platform([operating_system, kernel, machine]: [&str; 3]) -> (Os, String, Arch) { (Os::from(&*operating_system.to_ascii_lowercase()), kernel.to_owned(), architecture(machine)) }

#[must_use]
pub fn architecture(machine: &str) -> Arch {
    match machine {
        "x86_64" => Arch::Amd64,
        "i386" | "i486" | "i586" | "i686" => Arch::i386,
        "aarch64" => Arch::ARM64,
        "aarch64_be" => Arch::ARM64be,
        "loongarch64" => Arch::LoongArch64,
        arm if arm.starts_with("armv") && arm.ends_with('l') => Arch::ARM,
        arm if arm == "armbe" || (arm.starts_with("armv") && arm.ends_with('b')) => Arch::ARMbe,
        native => Arch::from(native),
    }
}

fn unreadable<E: Into<Box<dyn Error + Send + Sync>>>(host: &str, subject: &str) -> impl FnOnce(E) -> MachineError {
    move |source| MachineError::Failed { host: host.to_owned(), operation: format!("read {subject}"), source: Some(source.into()) }
}

fn boot_id(host: &str, reading: Result<String, MachineError>) -> Fact<Uuid> {
    reading
        .and_then(|text| Uuid::parse_str(text.trim_ascii()).map_err(|source| MachineError::Malformed { host: host.to_owned(), subject: "boot identity".to_owned(), source: Some(Box::new(source)) }))
        .into()
}

#[cfg(any(target_os = "linux", feature = "ssh"))]
fn decode<T>(host: &str, subject: &str, text: Result<String, MachineError>, parse: impl FnOnce(&str) -> Option<T>) -> Fact<T> {
    text.and_then(|text| parse(&text).ok_or_else(|| MachineError::Malformed { host: host.to_owned(), subject: subject.to_owned(), source: None })).into()
}
