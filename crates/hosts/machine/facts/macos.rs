use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::{io, thread};

use sysctl::{Ctl, Sysctl};
use sysinfo::{Disks, LoadAvg, MemoryRefreshKind, Networks, RefreshKind, System};
use uuid::Uuid;

use super::{Activity, DiskActivity, Distribution, Fact, FilesystemUsage, Host, InterfaceActivity, Memory, platform, unreadable};
use crate::errors::MachineError;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::cast_possible_truncation, reason = "Linux states a load average with two decimals, which `f32` holds")]
pub(super) fn observe(host: &str) -> Host {
    fn read<T, E: Into<Box<dyn core::error::Error + Send + Sync>>>(host: &str, subject: &str, reading: Result<T, E>) -> Result<T, MachineError> {
        reading.map_err(|source| unreadable(host, subject, Some(source.into())))
    }
    let native = rustix::system::uname();
    let [operating_system, kernel, machine] = [native.sysname(), native.release(), native.machine()].map(|name| name.to_string_lossy());
    let (operating_system, kernel, architecture) = platform([&operating_system, &kernel, &machine]);
    let (disks, filesystems) = match read(host, "disks", Disks::new_with_refreshed_list()) {
        Ok(disks) => {
            let activity = disks.iter().map(|disk| {
                let usage = disk.usage();
                (disk.name().display().to_string(), DiskActivity { reads: None, read_bytes: usage.total_read_bytes, writes: None, written_bytes: usage.total_written_bytes })
            });
            let used = disks.iter().map(|disk| FilesystemUsage {
                device: disk.name().display().to_string(),
                kind: disk.file_system().display().to_string(),
                mount: disk.mount_point().to_owned(),
                capacity_bytes: disk.total_space(),
                used_bytes: disk.total_space().saturating_sub(disk.available_space()),
                available_bytes: disk.available_space(),
            });
            (Fact(Ok(activity.collect())), Fact(Ok(used.collect())))
        }
        Err(source) => {
            let shared = Arc::new(source);
            (Fact(Err(shared.clone())), Fact(Err(shared)))
        }
    };
    let interfaces = read(host, "network activity", Networks::new_with_refreshed_list()).map(|networks| {
        let activity = networks.iter().map(|(name, network)| {
            let counted = InterfaceActivity {
                received_bytes: network.total_received(),
                receive_errors: network.total_errors_on_received(),
                sent_bytes: network.total_transmitted(),
                send_errors: network.total_errors_on_transmitted(),
            };
            (name.display().to_string(), counted)
        });
        activity.collect()
    });
    Host {
        architecture,
        operating_system,
        kernel,
        distribution: read(host, "distribution", System::os_version())
            .and_then(|version| Ok(Distribution { id: Some(System::distribution_id()), version: Some(version), name: Some(read(host, "distribution", System::long_os_version())?) }))
            .into(),
        boot_id: read(host, "boot identity", Ctl::new("kern.bootsessionuuid").and_then(|control| control.value_string()))
            .and_then(|text| read(host, "boot identity", Uuid::parse_str(text.trim_ascii())))
            .into(),
        cpus: read(host, "online CPU count", thread::available_parallelism().and_then(|count| NonZero::try_from(count).map_err(io::Error::other))).into(),
        memory: read(host, "memory", System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())))
            .and_then(|system| {
                let total = NonZero::new(system.total_memory()).ok_or_else(|| unreadable(host, "memory", None))?;
                Ok(Memory { total, available: Some(system.available_memory()).filter(|&available| available > 0) })
            })
            .into(),
        load: read(host, "load average", System::load_average()).map(|LoadAvg { one, five, fifteen }| [one, five, fifteen].map(|load| load as f32)).into(),
        pressure: BTreeMap::new(),
        activity: Activity {
            uptime_seconds: read(host, "uptime", System::uptime()).map(|seconds| Duration::from_secs(seconds).as_secs_f64()).into(),
            cpu_seconds: Err(unreadable(host, "processor time", None)).into(),
            disks,
            interfaces: interfaces.into(),
            filesystems,
        },
    }
}
