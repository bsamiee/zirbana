use core::net::{Ipv4Addr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::{collections::BTreeMap, io, thread};

use oci_spec::image::Os;
use sysctl::{Ctl, Sysctl};
use sysinfo::{Disks, LoadAvg, MemoryRefreshKind, Networks, RefreshKind, System};
use uuid::Uuid;

use super::network::{Program, Socket};
use super::{Activity, DiskActivity, Distribution, Fact, Host, InterfaceActivity, Memory, Swap, architecture, storage::Filesystem};
use crate::commands::shell;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_possible_truncation, reason = "Host reports load averages as single-precision numbers across platforms")]
pub(super) fn observe(machine: &Machine) -> Host {
    fn read<T, E: Into<Box<dyn core::error::Error + Send + Sync>>>(machine: &Machine, subject: &str, reading: Result<T, E>) -> Fact<T> {
        reading.map_err(|source| machine.malformed(subject, Some(source.into()))).into()
    }
    let native = rustix::system::uname();
    let [operating_system, kernel, processor] = [native.sysname(), native.release(), native.machine()].map(|name| name.to_string_lossy());
    let (operating_system, architecture) = (Os::from(&*operating_system.to_ascii_lowercase()), architecture(&processor));
    let disks = read(machine, "disks", Disks::new_with_refreshed_list());
    let interface = |network: &sysinfo::NetworkData| InterfaceActivity {
        received_bytes: network.total_received(),
        receive_errors: network.total_errors_on_received(),
        sent_bytes: network.total_transmitted(),
        send_errors: network.total_errors_on_transmitted(),
    };
    Host {
        architecture,
        operating_system,
        kernel: kernel.into_owned(),
        distribution: read(
            machine,
            "distribution",
            System::os_version().and_then(|version| Ok(Distribution { id: System::distribution_id(), like: Vec::new(), version: Some(version), codename: None, name: System::long_os_version()? })),
        ),
        boot_id: read(machine, "boot identity", Ctl::new("kern.bootsessionuuid").and_then(|control| control.value_string()))
            .and_then(|text| Uuid::parse_str(text.trim_ascii()).map_err(|source| machine.malformed("boot identity", Some(source.into())))),
        cpus: read(machine, "online CPU count", thread::available_parallelism().and_then(|count| NonZero::try_from(count).map_err(io::Error::other))),
        memory: read(machine, "memory", System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()))).and_then(|system| {
            let total = NonZero::new(system.total_memory()).ok_or_else(|| machine.malformed("memory", None))?;
            let swap = NonZero::new(system.total_swap()).map(|size| Swap { total: size, free: system.free_swap() });
            Ok(Memory { total, available: Some(system.available_memory()).filter(|&available| available > 0), swap })
        }),
        load: read(machine, "load average", System::load_average().map(|LoadAvg { one, five, fifteen }| [one, five, fifteen].map(|load| load as f32))),
        pressure: BTreeMap::new(),
        activity: Activity {
            uptime_seconds: read(machine, "uptime", System::uptime().map(|seconds| Duration::from_secs(seconds).as_secs_f64())),
            cpu_seconds: Fact(Ok(BTreeMap::new())),
            disks: disks.and_then(|disks| {
                let activity = disks.iter().map(|disk| {
                    let usage = disk.usage();
                    (disk.name().display().to_string(), DiskActivity { number: None, reads: None, read_bytes: usage.total_read_bytes, writes: None, written_bytes: usage.total_written_bytes })
                });
                Ok(activity.collect())
            }),
            interfaces: read(machine, "network activity", Networks::new_with_refreshed_list())
                .and_then(|networks| Ok(networks.iter().map(|(name, network)| (name.display().to_string(), interface(network))).collect())),
            filesystems: disks.and_then(|disks| {
                let filesystems = disks.iter().map(|disk| Filesystem {
                    device: disk.name().display().to_string(),
                    kind: disk.file_system().display().to_string(),
                    mount: disk.mount_point().to_owned(),
                    read_only: disk.is_read_only(),
                    capacity_bytes: disk.total_space(),
                    free_bytes: disk.available_space(),
                    available_bytes: disk.available_space(),
                    total_inodes: 0,
                    free_inodes: 0,
                });
                Ok(filesystems.collect())
            }),
        },
    }
}

pub(super) async fn sockets(machine: &Machine) -> Result<Vec<Socket>, MachineError> {
    const LIST: &str = "lsof -nP +c 0 -iTCP -sTCP:LISTEN,ESTABLISHED -Fpcn || :";
    let printed = String::from_utf8_lossy_owned(machine.exec(shell(LIST)).await?);
    let sockets = printed.lines().scan(Program { pid: 0, name: String::new() }, |program, line| {
        Some(match line.split_at_checked(1).unwrap_or_default() {
            ("p", pid) => {
                program.pid = pid.parse().ok()?;
                None
            }
            ("c", name) => {
                name.clone_into(&mut program.name);
                None
            }
            ("n", ends) => socket(ends, program),
            _ => None,
        })
    });
    Ok(sockets.flatten().collect())
}

fn socket(ends: &str, program: &Program) -> Option<Socket> {
    let read = |end: &str| match end.strip_prefix("*:") {
        Some(port) => Some(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port.parse().ok()?))),
        None => end.parse().ok(),
    };
    let (address, peer) = match ends.split_once("->") {
        Some((local, peer)) => (read(local)?, Some(read(peer)?)),
        None => (read(ends)?, None),
    };
    Some(Socket { address, peer, program: Some(program.clone()) })
}
