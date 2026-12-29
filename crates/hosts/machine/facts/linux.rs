use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use bytesize::KIB;
use procfs_core::net::{InterfaceDeviceStatus, TcpNetEntries, TcpState};
use procfs_core::{CpuTime, DiskStats, ExplicitSystemInfo, FromBufRead, FromBufReadSI, FromRead, KernelStats, LoadAverage, Uptime, parse_pressure_record};
use uuid::Uuid;

use super::network::{Program, Socket};
use super::storage::Filesystem;
use super::{Activity, DiskActivity, Distribution, Fact, Host, InterfaceActivity, Memory, Pressure, PressureResource, Swap, platform};
use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::assignments;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const PROBES: [&str; 12] = [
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
    r#"while read -r major minor name counts; do
        read -r hidden 2>/dev/null </sys/class/block/"$name"/hidden && [ "$hidden" = 1 ] || echo "$major $minor $name $counts"
    done </proc/diskstats"#,
    "cat /proc/net/dev",
];

const SYSTEM: ExplicitSystemInfo = ExplicitSystemInfo { boot_time_secs: 0, ticks_per_second: 100, page_size: 4096, is_little_endian: true };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(machine: &Machine) -> Result<Host, MachineError> {
    let (probed, filesystems) = tokio::join!(machine.batch(PROBES, [""; 0]), Filesystem::local(machine));
    let mut commands = PROBES.into_iter();
    let [names, release, boot, stat, meminfo, loadavg, cpu, memory, io, uptime, disks, interfaces] = probed?.map(|output| {
        let command = commands.next().unwrap_or_default();
        machine.require_success(output, || command.to_owned()).map(|printed| (command, String::from_utf8_lossy_owned(printed)))
    });
    let (_, names) = names?;
    let (operating_system, kernel, architecture) = platform(names.split_ascii_whitespace().next_chunk().map_err(|_| machine.malformed("kernel platform", None))?);
    let stat = read(machine, stat, |text| Ok(KernelStats::from_buf_read(text.as_bytes(), &SYSTEM)?));
    let pressure = |(resource, report)| {
        let pressure = read(machine, report, |text| {
            let record = |scope| text.lines().find(|line| line.starts_with(scope)).map(parse_pressure_record).transpose();
            Ok(Pressure { some: record("some ")?.ok_or("no share of stalled tasks")?, full: record("full ")?.filter(|_| resource != PressureResource::Cpu) })
        });
        (resource, pressure)
    };
    Ok(Host {
        architecture,
        operating_system,
        kernel,
        distribution: read(machine, release, |text| {
            let mut variables = assignments(text.as_bytes())?;
            Ok(Distribution { id: variables.remove("ID"), version: variables.remove("VERSION_ID"), name: variables.remove("PRETTY_NAME") })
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
                let active = DiskStats::from_buf_read(text.as_bytes())?.0.into_iter().filter(|disk| disk.reads > 0 || disk.writes > 0);
                let activity = active.map(|disk| {
                    let [read_bytes, written_bytes] = [disk.sectors_read, disk.sectors_written].map(|sectors| sectors.saturating_mul(SECTOR));
                    let number = Some(format!("{}:{}", disk.major, disk.minor));
                    (disk.name, DiskActivity { number, reads: Some(disk.reads), read_bytes, writes: Some(disk.writes), written_bytes })
                });
                Ok(activity.collect())
            }),
            interfaces: read(machine, interfaces, |text| {
                let activity = InterfaceDeviceStatus::from_buf_read(text.as_bytes())?.0.into_values().map(|device| {
                    (device.name, InterfaceActivity { received_bytes: device.recv_bytes, receive_errors: device.recv_errs, sent_bytes: device.sent_bytes, send_errors: device.sent_errs })
                });
                Ok(activity.collect())
            }),
            filesystems: filesystems.into(),
        },
    })
}

fn read<T>(machine: &Machine, printed: Result<(&'static str, String), MachineError>, decode: impl FnOnce(&str) -> Result<T, Box<dyn core::error::Error + Send + Sync>>) -> Fact<T> {
    printed.and_then(|(command, text)| decode(&text).map_err(|source| machine.malformed(format!("reply to `{command}`"), Some(source)))).into()
}

fn modes(time: &CpuTime) -> BTreeMap<&'static str, f64> {
    let modes = [
        ("user", Some(time.user_duration())),
        ("nice", Some(time.nice_duration())),
        ("system", Some(time.system_duration())),
        ("idle", Some(time.idle_duration())),
        ("iowait", time.iowait_duration()),
        ("interrupt", time.irq_duration()),
        ("softirq", time.softirq_duration()),
        ("steal", time.steal_duration()),
    ];
    modes.into_iter().filter_map(|(mode, spent)| Some((mode, spent?.as_secs_f64()))).collect()
}

// --- [SOCKETS]

pub(super) async fn sockets(machine: &Machine) -> Result<Vec<Socket>, MachineError> {
    const TABLES: &str = r"cat /proc/net/tcp
[ ! -e /proc/net/tcp6 ] || sed 1d /proc/net/tcp6
echo
find /proc/[0-9]*/exe /proc/[0-9]*/fd \( -name exe -o -lname 'socket:*' \) -printf '%p %l\n' 2>/dev/null || :";
    let printed = String::from_utf8_lossy_owned(machine.exec(shell(TABLES, [""; 0]), &[], Privilege::User).await?);
    let (table, links) = printed.split_once("\n\n").unwrap_or((&printed, ""));
    let TcpNetEntries(entries) = TcpNetEntries::from_buf_read(table.as_bytes(), &SYSTEM).map_err(|source| machine.malformed("TCP socket table", Some(source.into())))?;
    let programs = programs(links);
    let sockets = entries.into_iter().filter_map(|entry| {
        let peer = match entry.state {
            TcpState::Listen => None,
            TcpState::Established => Some(entry.remote_address),
            _ => return None,
        };
        Some(Socket { address: entry.local_address, peer, program: programs.get(&entry.inode).cloned() })
    });
    Ok(sockets.collect())
}

fn programs(links: &str) -> BTreeMap<u64, Program> {
    let links = links.lines().filter_map(|line| {
        let (path, target) = line.strip_prefix("/proc/")?.split_once(' ')?;
        let (pid, link) = path.split_once('/')?;
        Some((pid.parse::<u32>().ok()?, link, target))
    });
    let executables = links.clone().filter(|(_, link, _)| *link == "exe");
    let names = executables.filter_map(|(pid, _, target)| Some((pid, Path::new(target.trim_end_matches(" (deleted)")).file_name()?.to_str()?))).collect::<BTreeMap<_, _>>();
    let sockets = links.filter_map(|(pid, _, target)| {
        let inode = target.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()?;
        Some((inode, Program { pid, name: (*names.get(&pid)?).to_owned() }))
    });
    sockets.collect()
}
