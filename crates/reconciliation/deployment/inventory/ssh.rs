use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;

use oci_spec::image::Arch;
use serde::Serialize;
use zirbana_ssh::{Connection, ran, succeeded};

use crate::DeploymentError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Observation {
    pub architecture: Arch,
    pub cpus: u64,
    pub memory_bytes: u64,
    pub available_memory_bytes: Option<u64>,
    pub operating_system: String,
    pub kernel: String,
    #[serde(skip)]
    pub(super) boot_id: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pressure: BTreeMap<&'static str, Pressure>,
    pub docker: Docker,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Pressure {
    Sample {
        some: Stall,
        #[serde(skip_serializing_if = "Option::is_none")]
        full: Option<Stall>,
    },
    Unreadable {
        error: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stall {
    avg10: f64,
    avg60: f64,
    avg300: f64,
    total_microseconds: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Docker {
    Available {
        id: Option<String>,
        name: Option<String>,
        version: Option<String>,
        distribution: Option<String>,
        cpus: Option<u64>,
        memory_bytes: Option<u64>,
        storage_driver: Option<String>,
        running_containers: Option<u64>,
    },
    Unavailable {
        error: String,
    },
}

impl Observation {
    pub(super) fn capacity(&self) -> (u64, u64) {
        match self.docker {
            Docker::Available { cpus, memory_bytes, .. } => (cpus.map_or(self.cpus, |limit| limit.min(self.cpus)), memory_bytes.map_or(self.memory_bytes, |limit| limit.min(self.memory_bytes))),
            Docker::Unavailable { .. } => (self.cpus, self.memory_bytes),
        }
    }
}

impl fmt::Display for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} CPUs, {} memory, {} {} ({})", self.cpus, bytesize::ByteSize(self.memory_bytes), self.operating_system, self.kernel, self.architecture)?;
        match &self.docker {
            Docker::Available { name, version, .. } => {
                write!(f, ", Docker {}", version.as_deref().unwrap_or("version unavailable"))?;
                name.iter().try_for_each(|name| write!(f, " on {name}"))
            }
            Docker::Unavailable { error } => write!(f, ", Docker unavailable ({error})"),
        }?;
        self.pressure.iter().try_for_each(|(resource, pressure)| match pressure {
            Pressure::Sample { some, full } => {
                write!(f, ", {resource} pressure {:.2}% over 10s", some.avg10)?;
                full.iter().try_for_each(|stall| write!(f, " ({:.2}% all non-idle tasks stalled)", stall.avg10))
            }
            Pressure::Unreadable { error } => write!(f, ", {resource} pressure unknown ({error})"),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn observe(connection: &Connection) -> Result<Observation, DeploymentError> {
    let pressure_paths = [("cpu", "/proc/pressure/cpu"), ("memory", "/proc/pressure/memory"), ("io", "/proc/pressure/io")];
    let hardware = async {
        let paths = ["/proc/stat", "/proc/meminfo", "/proc/sys/kernel/random/boot_id"];
        let (system, proc) =
            tokio::join!(succeeded(connection, ["uname", "-srm"], &[]), ran(connection, ["tail", "-n", "+1", "--"].into_iter().chain(paths).chain(pressure_paths.map(|(_, path)| path)), &[]),);
        let (system, proc) = match (system, proc) {
            (Ok(system), Ok(proc)) => Ok((system, proc)),
            (Err(system), Err(proc)) => Err(io::Error::other(format!("{system}; {proc}")).into()),
            (Err(error), _) | (_, Err(error)) => Err(DeploymentError::from(error)),
        }?;
        let missing = |field| io::Error::new(io::ErrorKind::InvalidData, format!("`{}` reported no {field}", connection.host()));
        let system = String::from_utf8_lossy(&system);
        let mut system = system.split_ascii_whitespace();
        let operating_system = system.next().ok_or_else(|| missing("operating system"))?.to_owned();
        let kernel = system.next().ok_or_else(|| missing("kernel release"))?.to_owned();
        let architecture = match system.next().ok_or_else(|| missing("architecture"))? {
            "x86_64" | "x86-64" => Arch::Amd64,
            "i386" | "i486" | "i586" | "i686" => Arch::i386,
            "aarch64" => Arch::ARM64,
            "aarch64_be" => Arch::ARM64be,
            "armv5l" | "armv6l" | "armv7l" | "armv8l" => Arch::ARM,
            "loongarch64" => Arch::LoongArch64,
            arch => Arch::from(arch),
        };
        let stdout = String::from_utf8_lossy(&proc.stdout);
        let files = stdout.split("==> ").filter_map(|section| section.split_once(" <==\n")).collect::<BTreeMap<_, _>>();
        let read = |path| {
            files.get(path).ok_or_else(|| {
                let stderr = String::from_utf8_lossy(&proc.stderr);
                io::Error::other(format!("{} did not report {path}: {}", connection.host(), stderr.trim()))
            })
        };
        let stat = read(paths[0])?;
        let count = stat
            .lines()
            .filter_map(|line| line.split_ascii_whitespace().next())
            .filter_map(|label| label.strip_prefix("cpu"))
            .filter(|cpu| !cpu.is_empty() && cpu.bytes().all(|digit| digit.is_ascii_digit()))
            .count();
        let cpus = u64::try_from(count).ok().and_then(NonZero::new).ok_or_else(|| missing("online CPUs"))?.get();
        let meminfo = read(paths[1])?;
        let memory = |field| {
            let mut reading = meminfo.lines().find_map(|line| line.strip_prefix(field))?.split_ascii_whitespace();
            match (reading.next()?.parse::<u64>().ok()?, reading.next()?) {
                (kibibytes, "kB") => kibibytes.checked_mul(bytesize::KIB),
                _ => None,
            }
        };
        let memory_bytes = memory("MemTotal:").filter(|bytes| *bytes > 0).ok_or_else(|| missing("total memory"))?;
        let boot_id = files.get(paths[2]).map(|text| text.trim()).filter(|text| !text.is_empty()).map(str::to_owned);
        let pressure = pressure_paths
            .into_iter()
            .filter_map(|(resource, path)| {
                let readings = files.get(path)?;
                let sample = |kind| {
                    readings
                        .lines()
                        .find_map(|line| {
                            let (scope, values) = line.split_once(' ')?;
                            (scope == kind).then(|| stall(values))
                        })
                        .transpose()
                };
                let pressure = match (sample("some"), (resource != "cpu").then(|| sample("full")).transpose()) {
                    (Ok(Some(some)), Ok(full)) => Pressure::Sample { some, full: full.flatten() },
                    (Err(some), Err(full)) => Pressure::Unreadable { error: format!("some: {some}; full: {full}") },
                    (Err(error), _) | (_, Err(error)) => Pressure::Unreadable { error },
                    (Ok(None), _) => Pressure::Unreadable { error: "no partial-stall sample".to_owned() },
                };
                Some((resource, pressure))
            })
            .collect();
        Ok::<_, DeploymentError>((architecture, cpus, memory_bytes, memory("MemAvailable:"), operating_system, kernel, boot_id, pressure))
    };
    let engine = async {
        let engine = zirbana_docker::dialed(connection)?;
        engine.info().await.map_err(zirbana_docker::DockerError::from)
    };
    let (hardware, engine) = tokio::join!(hardware, engine);
    let (architecture, cpus, memory_bytes, available_memory_bytes, operating_system, kernel, boot_id, pressure) = hardware?;
    let docker = match engine {
        Ok(info) => Docker::Available {
            id: info.id.filter(|id| !id.is_empty()),
            name: info.name,
            version: info.server_version,
            distribution: info.operating_system,
            cpus: info.ncpu.and_then(|count| u64::try_from(count).ok()).filter(|count| *count > 0),
            memory_bytes: info.mem_total.and_then(|bytes| u64::try_from(bytes).ok()).filter(|bytes| *bytes > 0),
            storage_driver: info.driver,
            running_containers: info.containers_running.and_then(|count| u64::try_from(count).ok()),
        },
        Err(error) => Docker::Unavailable { error: Report::new(error).to_string() },
    };
    Ok(Observation { architecture, cpus, memory_bytes, available_memory_bytes, operating_system, kernel, boot_id, pressure, docker })
}

fn stall(values: &str) -> Result<Stall, String> {
    let fields = values.split_ascii_whitespace().filter_map(|value| value.split_once('=')).collect::<BTreeMap<_, _>>();
    let malformed = |field| format!("{field} is missing or malformed");
    let percent = |field| fields.get(field).and_then(|value| value.parse().ok()).filter(|value| (0.0..=100.0).contains(value)).ok_or_else(|| malformed(field));
    Ok(Stall {
        avg10: percent("avg10")?,
        avg60: percent("avg60")?,
        avg300: percent("avg300")?,
        total_microseconds: fields.get("total").and_then(|value| value.parse().ok()).ok_or_else(|| malformed("total"))?,
    })
}
