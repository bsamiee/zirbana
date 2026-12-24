#[cfg(feature = "ssh")]
use core::array;
use core::num::NonZero;
use core::time::Duration;

use oci_spec::image::{Arch, Os};

#[cfg(feature = "ssh")]
use super::platform;
#[cfg(target_os = "linux")]
use super::unreadable;
use super::{Distribution, Host, Memory, Pressure, PressureResource, Stall, decode};
use crate::errors::MachineError;
#[cfg(feature = "ssh")]
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: &str = "/etc/os-release";
const VENDOR_RELEASE: &str = "/usr/lib/os-release";
const SOURCES: [&str; 8] = [RELEASE, "/proc/sys/kernel/random/boot_id", "/proc/stat", "/proc/meminfo", "/proc/loadavg", "/proc/pressure/cpu", "/proc/pressure/memory", "/proc/pressure/io"];

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub(super) fn local(host: &str, platform: (Os, String, Arch)) -> Host {
    let read = |source| match fs_err::read_to_string(source) {
        Err(error) if source == RELEASE && error.kind() == std::io::ErrorKind::NotFound => fs_err::read_to_string(VENDOR_RELEASE).map_err(unreadable(host, VENDOR_RELEASE)),
        result => result.map_err(unreadable(host, source)),
    };
    self::host(host, platform, SOURCES.map(read))
}

#[cfg(feature = "ssh")]
pub(super) async fn remote(machine: &Machine) -> Result<Host, MachineError> {
    let commands: [_; SOURCES.len() + 1] = array::from_fn(|index| match SOURCES.get(index).copied() {
        Some(RELEASE) => format!("test -e {RELEASE} || exec cat {VENDOR_RELEASE}; exec cat {RELEASE}"),
        Some(source) => format!("cat {source}"),
        None => "uname -srm".to_owned(),
    });
    let mut outputs = machine.batch(commands.each_ref().map(String::as_str), [""; 0]).await?.into_iter();
    let [readings @ .., names] = commands.map(|command| {
        let output = machine.require_success(outputs.next().ok_or_else(|| machine.malformed(command.as_str(), None))?, || command.clone())?;
        String::from_utf8(output.stdout).map_err(|source| machine.malformed(command, Some(Box::new(source))))
    });
    let names = names?;
    let names = names.split_ascii_whitespace().next_chunk().map_err(|_| machine.malformed("kernel platform", None))?;
    Ok(host(&machine.host(), platform(names), readings))
}

fn host(host: &str, (operating_system, kernel, architecture): (Os, String, Arch), [release, boot, stat, meminfo, loadavg, cpu, memory, io]: [Result<String, MachineError>; SOURCES.len()]) -> Host {
    Host {
        architecture,
        operating_system,
        kernel,
        distribution: decode(host, "distribution", release, distribution),
        boot_id: decode(host, "boot identity", boot, |text| text.trim_ascii().parse().ok()),
        cpus: decode(host, "online CPU count", stat, |text| {
            let count = text.lines().filter_map(|line| line.split_ascii_whitespace().next()?.strip_prefix("cpu")?.parse::<u32>().ok()).count();
            NonZero::new(u32::try_from(count).ok()?)
        }),
        memory: decode(host, "memory", meminfo, |text| {
            let bytes = |field| text.lines().find_map(|line| line.strip_prefix(field))?.trim_ascii().strip_suffix(" kB")?.parse::<u64>().ok()?.checked_mul(bytesize::KIB);
            Some(Memory { total: NonZero::new(bytes("MemTotal:")?)?, available: bytes("MemAvailable:") })
        }),
        load: decode(host, "load average", loadavg, |text| {
            let [one, five, fifteen] = text.split_ascii_whitespace().next_chunk().ok()?;
            Some([one.parse().ok()?, five.parse().ok()?, fifteen.parse().ok()?])
        }),
        pressure: [(PressureResource::Cpu, cpu), (PressureResource::Memory, memory), (PressureResource::Io, io)]
            .map(|(resource, report)| (resource, decode(host, &format!("{resource} pressure"), report, |text| stalls(resource, text))))
            .into(),
    }
}

fn distribution(text: &str) -> Option<Distribution> {
    let mut release = Distribution { id: None, version: None, name: None };
    for line in text.lines().map(str::trim_ascii).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let Some((name, value)) = line.split_once('=') else { continue };
        let field = match name {
            "ID" => &mut release.id,
            "VERSION_ID" => &mut release.version,
            "PRETTY_NAME" => &mut release.name,
            _ => continue,
        };
        *field = Some(shlex::split(value)?.join(" "));
    }
    Some(release)
}

fn stalls(resource: PressureResource, report: &str) -> Option<Pressure> {
    let reading = |scope| report.lines().find_map(|line| line.strip_prefix(scope));
    let stall = |fields: &str| {
        let value = |name| fields.split_ascii_whitespace().find_map(|field| field.strip_prefix(name));
        Some(Stall {
            avg10: value("avg10=")?.parse().ok()?,
            avg60: value("avg60=")?.parse().ok()?,
            avg300: value("avg300=")?.parse().ok()?,
            total: Duration::from_micros(value("total=")?.parse().ok()?),
        })
    };
    let full = match (resource, reading("full ")) {
        (PressureResource::Cpu, _) | (_, None) => None,
        (_, Some(fields)) => Some(stall(fields)?),
    };
    Some(Pressure { some: stall(reading("some ")?)?, full })
}
