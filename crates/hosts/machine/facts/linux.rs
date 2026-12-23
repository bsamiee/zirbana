#[cfg(feature = "ssh")]
use core::array;

use oci_spec::image::{Arch, Os};
use serde_json::Value;

#[cfg(feature = "ssh")]
use super::platform;
#[cfg(target_os = "linux")]
use super::unreadable;
use super::{Host, PressureResource, decode};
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

fn stalls(resource: PressureResource, report: &str) -> Value {
    let stall = |fields: &str| fields.split_ascii_whitespace().filter_map(|field| field.split_once('=')).map(|(name, amount)| (name, scalar(amount))).collect::<Value>();
    report.lines().filter_map(|line| line.split_once(' ')).filter(|&(scope, _)| (resource, scope) != (PressureResource::Cpu, "full")).map(|(scope, fields)| (scope, stall(fields))).collect()
}

fn bytes(amount: &str) -> Value { amount.strip_suffix(" kB").and_then(|count| count.parse::<u64>().ok()?.checked_mul(bytesize::KIB)).map_or_else(|| amount.into(), Value::from) }

fn scalar(text: &str) -> Value { text.parse().unwrap_or_else(|_| text.into()) }
