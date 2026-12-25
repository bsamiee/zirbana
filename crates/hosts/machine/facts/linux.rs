use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use bytesize::KIB;
use itertools::Itertools;
use procfs_core::net::InterfaceDeviceStatus;
use procfs_core::{CpuTime, DiskStats, ExplicitSystemInfo, FromBufRead, FromBufReadSI, FromRead, KernelStats, LoadAverage, Uptime, parse_pressure_record};
use uuid::Uuid;

use super::{Activity, DiskActivity, Distribution, Fact, FilesystemUsage, Host, InterfaceActivity, Memory, Pressure, PressureResource, Swap, platform};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const FILESYSTEMS: &str = r#"
    seen=' '
    while read -r _ _ device _ target details; do
        details=${details#* - }
        kind=${details%% *} details=${details#* }
        source=${details%% *} options=${details##* }
        case "$kind $source $target" in
            overlay\ *\ / | *\ /dev/*\ *) ;;
            autofs\ * | ceph\ * | overlay\ * | *:*\ * | *\ //*) continue;;
        esac
        case $seen in *" $device "*) continue;; esac
        seen="$seen$device "
        case $source$target in *\\*) source=$(printf '%b' "$source") target=$(printf '%b' "$target");; esac
        printf '%s\037%s\037%s\037%s\037%s\036' "$kind" "$source" "$target" "${options%%,*}" "$(stat -f -c '%S %b %f %a' -- "$target")"
    done < /proc/self/mountinfo"#;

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
    FILESYSTEMS,
];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(machine: &Machine) -> Result<Host, MachineError> {
    let mut commands = PROBES.into_iter();
    let [names, release, boot, stat, meminfo, loadavg, cpu, memory, io, uptime, disks, interfaces, filesystems] = machine.batch(PROBES, [""; 0]).await?.map(|output| {
        let command = match commands.next() {
            Some(FILESYSTEMS) | None => "stat -f on each mount",
            Some(command) => command,
        };
        machine.require_success(output, || command.to_owned()).map(|printed| (command, String::from_utf8_lossy_owned(printed)))
    });
    let (_, names) = names?;
    let (operating_system, kernel, architecture) = platform(names.split_ascii_whitespace().next_chunk().map_err(|_| machine.malformed("kernel platform", None))?);
    let stat = read(machine, stat, |text| {
        let system = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 100, page_size: 4096, is_little_endian: true };
        Ok(KernelStats::from_buf_read(text.as_bytes(), &system)?)
    });
    let pressure = |(resource, report)| {
        let stalled = read(machine, report, |text| {
            let record = |scope| text.lines().find(|line| line.starts_with(scope)).map(parse_pressure_record).transpose();
            Ok(Pressure { some: record("some ")?.ok_or("no share of stalled tasks")?, full: record("full ")?.filter(|_| resource != PressureResource::Cpu) })
        });
        (resource, stalled)
    };
    Ok(Host {
        architecture,
        operating_system,
        kernel,
        distribution: read(machine, release, |text| {
            let mut stated = text.lines().filter_map(|line| line.split_once('=')).filter_map(|(name, value)| Some((name.trim_ascii(), shlex::split(value)?.join(" ")))).collect::<BTreeMap<_, _>>();
            Ok(Distribution { id: stated.remove("ID"), version: stated.remove("VERSION_ID"), name: stated.remove("PRETTY_NAME") })
        }),
        boot_id: read(machine, boot, |text| Ok(Uuid::parse_str(text.trim_ascii())?)),
        cpus: stat.and_then(|stats| u32::try_from(stats.cpu_time.len()).ok().and_then(NonZero::new).ok_or_else(|| machine.malformed("online CPU count", None))),
        memory: read(machine, meminfo, |text| {
            let bytes = |field| text.lines().find_map(|line| line.strip_prefix(field))?.trim_ascii().strip_suffix(" kB")?.parse::<u64>().ok()?.checked_mul(KIB);
            Ok(Memory {
                total: bytes("MemTotal:").and_then(NonZero::new).ok_or("no total")?,
                available: bytes("MemAvailable:"),
                swap: bytes("SwapTotal:").and_then(NonZero::new).zip(bytes("SwapFree:")).map(|(total, free)| Swap { total, free }),
            })
        }),
        load: read(machine, loadavg, |text| Ok(LoadAverage::from_read(text.as_bytes()).map(|LoadAverage { one, five, fifteen, .. }| [one, five, fifteen])?)),
        pressure: [(PressureResource::Cpu, cpu), (PressureResource::Memory, memory), (PressureResource::Io, io)].map(pressure).into(),
        activity: Activity {
            uptime_seconds: read(machine, uptime, |text| Ok(Uptime::from_read(text.as_bytes())?.uptime)),
            cpu_seconds: stat.and_then(|stats| Ok(modes(&stats.total))),
            disks: read(machine, disks, |text| {
                const SECTOR: u64 = 512;
                let used = DiskStats::from_buf_read(text.as_bytes())?.0.into_iter().filter(|disk| disk.reads > 0 || disk.writes > 0);
                let activity = used.map(|disk| {
                    let [read_bytes, written_bytes] = [disk.sectors_read, disk.sectors_written].map(|sectors| sectors.saturating_mul(SECTOR));
                    (disk.name, DiskActivity { reads: Some(disk.reads), read_bytes, writes: Some(disk.writes), written_bytes })
                });
                Ok(activity.collect())
            }),
            interfaces: read(machine, interfaces, |text| {
                let activity = InterfaceDeviceStatus::from_buf_read(text.as_bytes())?.0.into_values().map(|device| {
                    (device.name, InterfaceActivity { received_bytes: device.recv_bytes, receive_errors: device.recv_errs, sent_bytes: device.sent_bytes, send_errors: device.sent_errs })
                });
                Ok(activity.collect())
            }),
            filesystems: read(machine, filesystems, |text| {
                let held = text.split_terminator('\u{1e}').filter_map(filesystem).map(|usage| (usage.mount.clone(), usage)).collect::<BTreeMap<_, _>>();
                Ok((!held.is_empty()).then(|| held.into_values().collect()).ok_or("no filesystem with a capacity")?)
            }),
        },
    })
}

fn read<T>(machine: &Machine, printed: Result<(&'static str, String), MachineError>, decode: impl FnOnce(&str) -> Result<T, Box<dyn core::error::Error + Send + Sync>>) -> Fact<T> {
    printed.and_then(|(command, text)| decode(&text).map_err(|source| machine.malformed(format!("reply to `{command}`"), Some(source)))).into()
}

fn modes(time: &CpuTime) -> BTreeMap<&'static str, f64> {
    let stated = [("user", time.user_duration()), ("nice", time.nice_duration()), ("system", time.system_duration()), ("idle", time.idle_duration())].map(|(mode, spent)| (mode, Some(spent)));
    let reported = [("iowait", time.iowait_duration()), ("interrupt", time.irq_duration()), ("softirq", time.softirq_duration()), ("steal", time.steal_duration())];
    stated.into_iter().chain(reported).filter_map(|(mode, spent)| Some((mode, spent?.as_secs_f64()))).collect()
}

fn filesystem(row: &str) -> Option<FilesystemUsage> {
    let [kind, device, mount, mode, counts] = row.split('\u{1f}').collect_array()?;
    let counts = counts.split(' ').map(|count| count.parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
    let [unit, capacity, free, available] = counts.into_iter().collect_array()?;
    let bytes = |count: u64| count.saturating_mul(unit);
    (capacity > 0).then(|| FilesystemUsage {
        device: device.to_owned(),
        kind: kind.to_owned(),
        mount: PathBuf::from(mount),
        read_only: mode == "ro",
        capacity_bytes: bytes(capacity),
        used_bytes: bytes(capacity.saturating_sub(free)),
        available_bytes: bytes(available),
    })
}
