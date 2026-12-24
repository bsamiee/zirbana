use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use bytesize::KIB;
use procfs_core::net::InterfaceDeviceStatus;
use procfs_core::{CpuTime, DiskStats, ExplicitSystemInfo, FromBufRead, FromBufReadSI, FromRead, KernelStats, LoadAverage, ProcResult, Uptime, parse_pressure_record};
use uuid::Uuid;

use super::{Activity, DiskActivity, Distribution, Fact, FilesystemUsage, Host, InterfaceActivity, Memory, Pressure, PressureResource, platform, unreadable};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const PROBES: [&str; 13] = [
    "uname -srm",
    "test -e /etc/os-release || exec cat /usr/lib/os-release; exec cat /etc/os-release",
    "cat /proc/sys/kernel/random/boot_id",
    "cat /proc/stat",
    "cat /proc/meminfo",
    "cat /proc/loadavg",
    "cat /proc/pressure/cpu",
    "cat /proc/pressure/memory",
    "cat /proc/pressure/io",
    "cat /proc/uptime",
    "cat /proc/diskstats",
    "cat /proc/net/dev",
    "df -PTkl 2>/dev/null || exec df -PTk",
];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(machine: &Machine) -> Result<Host, MachineError> {
    let host = &*machine.host();
    let mut commands = PROBES.into_iter();
    let [names, release, boot, stat, meminfo, loadavg, cpu, memory, io, uptime, disks, interfaces, filesystems] = machine.batch(PROBES, [""; 0]).await?.map(|output| {
        let command = commands.next().unwrap_or_default();
        let printed = machine.require_success(output, || command.to_owned())?;
        String::from_utf8(printed).map_err(|source| unreadable(host, command, Some(Box::new(source))))
    });
    let names = names?;
    let names = names.split_ascii_whitespace().next_chunk().map_err(|_| unreadable(host, "kernel platform", None))?;
    let (operating_system, kernel, architecture) = platform(names);
    let stat = stat.map(|text| {
        let system = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 100, page_size: 4096, is_little_endian: true };
        KernelStats::from_buf_read(text.as_bytes(), &system).map_err(|source| unreadable(host, "processor time", Some(Box::new(source))))
    });
    let (cpus, processor_time) = match stat.flatten() {
        Ok(stats) => (u32::try_from(stats.cpu_time.len()).ok().and_then(NonZero::new).ok_or_else(|| unreadable(host, "online CPU count", None)).into(), Fact(Ok(modes(&stats.total)))),
        Err(source) => {
            let shared = Arc::new(source);
            (Fact(Err(shared.clone())), Fact(Err(shared)))
        }
    };
    Ok(Host {
        architecture,
        operating_system,
        kernel,
        distribution: decode(host, "distribution", release, distribution),
        boot_id: boot.and_then(|text| Uuid::parse_str(text.trim_ascii()).map_err(|source| unreadable(host, "boot identity", Some(Box::new(source))))).into(),
        cpus,
        memory: decode(host, "memory", meminfo, |text| {
            let bytes = |field| text.lines().find_map(|line| line.strip_prefix(field))?.trim_ascii().strip_suffix(" kB")?.parse::<u64>().ok()?.checked_mul(KIB);
            Some(Memory { total: NonZero::new(bytes("MemTotal:")?)?, available: bytes("MemAvailable:") })
        }),
        load: parse(host, "load average", loadavg, |text| LoadAverage::from_read(text).map(|LoadAverage { one, five, fifteen, .. }| [one, five, fifteen])),
        pressure: [(PressureResource::Cpu, cpu), (PressureResource::Memory, memory), (PressureResource::Io, io)]
            .map(|(resource, report)| {
                let stalled = |text: &str| {
                    let record = |scope| text.lines().find(|line| line.starts_with(scope)).and_then(|line| parse_pressure_record(line).ok());
                    Some(Pressure { some: record("some ")?, full: record("full ").filter(|_| resource != PressureResource::Cpu) })
                };
                (resource, decode(host, &format!("{resource} pressure"), report, stalled))
            })
            .into(),
        activity: Activity {
            uptime_seconds: parse(host, "uptime", uptime, |text| Uptime::from_read(text).map(|read| read.uptime)),
            cpu_seconds: processor_time,
            disks: parse(host, "disk activity", disks, |text| {
                const SECTOR: u64 = 512;
                let used = DiskStats::from_buf_read(text)?.0.into_iter().filter(|disk| disk.reads > 0 || disk.writes > 0);
                let activity = used.map(|disk| {
                    let [read_bytes, written_bytes] = [disk.sectors_read, disk.sectors_written].map(|sectors| sectors.saturating_mul(SECTOR));
                    (disk.name, DiskActivity { reads: Some(disk.reads), read_bytes, writes: Some(disk.writes), written_bytes })
                });
                Ok(activity.collect())
            }),
            interfaces: parse(host, "network activity", interfaces, |text| {
                let activity = InterfaceDeviceStatus::from_buf_read(text)?.0.into_values().map(|device| {
                    let counted = InterfaceActivity { received_bytes: device.recv_bytes, receive_errors: device.recv_errs, sent_bytes: device.sent_bytes, send_errors: device.sent_errs };
                    (device.name, counted)
                });
                Ok(activity.collect())
            }),
            filesystems: decode(host, "filesystem usage", filesystems, |text| text.lines().skip(1).map(filesystem).collect()),
        },
    })
}

fn decode<T>(host: &str, subject: &str, text: Result<String, MachineError>, read: impl FnOnce(&str) -> Option<T>) -> Fact<T> {
    text.and_then(|text| read(&text).ok_or_else(|| unreadable(host, subject, None))).into()
}

fn parse<T>(host: &str, subject: &str, text: Result<String, MachineError>, read: impl FnOnce(&[u8]) -> ProcResult<T>) -> Fact<T> {
    text.and_then(|text| read(text.as_bytes()).map_err(|source| unreadable(host, subject, Some(Box::new(source))))).into()
}

fn modes(time: &CpuTime) -> BTreeMap<&'static str, f64> {
    let stated = [("user", Some(time.user_duration())), ("nice", Some(time.nice_duration())), ("system", Some(time.system_duration())), ("idle", Some(time.idle_duration()))];
    let reported = [("iowait", time.iowait_duration()), ("interrupt", time.irq_duration()), ("softirq", time.softirq_duration()), ("steal", time.steal_duration())];
    stated.into_iter().chain(reported).filter_map(|(mode, spent)| Some((mode, spent?.as_secs_f64()))).collect()
}

fn filesystem(line: &str) -> Option<FilesystemUsage> {
    let mut rest = line;
    let mut field = || {
        let (value, after) = rest.trim_ascii_start().split_once(|character: char| character.is_ascii_whitespace())?;
        rest = after;
        Some(value)
    };
    let (device, kind) = (field()?.to_owned(), field()?.to_owned());
    let mut bytes = || field()?.parse::<u64>().ok()?.checked_mul(KIB);
    let (capacity_bytes, used_bytes, available_bytes) = (bytes()?, bytes()?, bytes()?);
    field()?;
    Some(FilesystemUsage { device, kind, mount: PathBuf::from(rest.trim_ascii_start()), capacity_bytes, used_bytes, available_bytes })
}

fn distribution(text: &str) -> Option<Distribution> {
    let stated = text.lines().map(str::trim_ascii).filter(|line| !line.starts_with('#')).filter_map(|line| line.split_once('='));
    stated.map(|(name, value)| Some((name, shlex::split(value)?.join(" ")))).try_fold(Distribution::default(), |release, field| {
        Some(match field? {
            ("ID", value) => Distribution { id: Some(value), ..release },
            ("VERSION_ID", value) => Distribution { version: Some(value), ..release },
            ("PRETTY_NAME", value) => Distribution { name: Some(value), ..release },
            _ => release,
        })
    })
}
