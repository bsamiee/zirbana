use core::{iter, num::NonZero, time::Duration};

use itertools::chain;
use jiff::{SignedDuration, Timestamp};
use oci_spec::image::Os;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{
    CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_FILESYSTEM_MODE, SYSTEM_FILESYSTEM_MOUNTPOINT, SYSTEM_FILESYSTEM_STATE, SYSTEM_FILESYSTEM_TYPE,
    SYSTEM_MEMORY_STATE, SYSTEM_PAGING_STATE,
};
use opentelemetry_semantic_conventions::metric::{
    SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_CPU_TIME, SYSTEM_DISK_IO, SYSTEM_DISK_OPERATIONS, SYSTEM_FILESYSTEM_LIMIT, SYSTEM_FILESYSTEM_USAGE, SYSTEM_FILESYSTEM_UTILIZATION, SYSTEM_MEMORY_LIMIT,
    SYSTEM_MEMORY_LINUX_AVAILABLE, SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION, SYSTEM_NETWORK_ERRORS, SYSTEM_NETWORK_IO, SYSTEM_PAGING_USAGE, SYSTEM_PAGING_UTILIZATION, SYSTEM_UPTIME,
};
use procfs_core::PressureRecord;
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{metrics, with_attributes};

use super::{Fact, Host, Memory, PressureResource, ratio, storage::Filesystem};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub fn metrics(&self, observed: Timestamp) -> Vec<Metric> {
        const DEVICE_NAME: &str = "system.device.name";

        fn read<T>(fact: &Fact<T>) -> Option<&T> { fact.0.as_ref().ok() }

        let uptime = read(&self.uptime_seconds).copied();
        let whole = [Gauge.double(SYSTEM_UPTIME, "s", uptime), UpDownCounter.integer(SYSTEM_CPU_LOGICAL_COUNT, "{cpu}", read(&self.cpus).map(|count| u64::from(count.get())))];
        let modes = read(&self.cpu_seconds).into_iter().flatten().flat_map(|(mode, &spent)| with_attributes([(CPU_MODE, *mode)], [Counter.double(SYSTEM_CPU_TIME, "s", spent)]));
        let load = read(&self.load).into_iter().flat_map(|&load| iter::zip(["system.cpu.load_average.1m", "system.cpu.load_average.5m", "system.cpu.load_average.15m"], load));
        let load = load.map(|(name, load)| Gauge.double(name, "{thread}", f64::from(load)));
        let capacity = |[usage, utilization, key]: [&'static str; 3], total: NonZero<u64>, state: &'static str, available: u64| {
            [("used", total.get().saturating_sub(available)), (state, available)]
                .into_iter()
                .flat_map(move |(state, bytes)| with_attributes([(key, state)], [UpDownCounter.integer(usage, "By", bytes), Gauge.double(utilization, "1", ratio(bytes, total.get()))]))
        };
        let memory = read(&self.memory).into_iter().flat_map(|&Memory { total, available, swap }| {
            let linux = available.filter(|_| self.platform.operating_system == Os::Linux);
            let whole = [UpDownCounter.integer(SYSTEM_MEMORY_LIMIT, "By", total.get()), UpDownCounter.integer(SYSTEM_MEMORY_LINUX_AVAILABLE, "By", linux)];
            let memory = available.map(|available| capacity([SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION, SYSTEM_MEMORY_STATE], total, "available", available));
            let paging = swap.map(|swap| capacity([SYSTEM_PAGING_USAGE, SYSTEM_PAGING_UTILIZATION, SYSTEM_PAGING_STATE], swap.total, "free", swap.free));
            chain!(whole, [memory, paging].into_iter().flatten().flatten())
        });
        let disks = read(&self.disks).into_iter().flatten().flat_map(|(device, disk)| {
            [("read", disk.read_bytes, disk.reads), ("write", disk.written_bytes, disk.writes)].into_iter().flat_map(move |(direction, bytes, count)| {
                let number = disk.number.as_deref().map(|number| ("system.device.number", number));
                let attributes = chain!([(DEVICE_NAME, device.as_str()), (DISK_IO_DIRECTION, direction)], number);
                with_attributes(attributes, [Counter.integer(SYSTEM_DISK_IO, "By", bytes), Counter.integer(SYSTEM_DISK_OPERATIONS, "{operation}", count)])
            })
        });
        let interfaces = read(&self.interfaces).into_iter().flatten().flat_map(|(name, link)| {
            [("receive", link.received_bytes, link.receive_errors), ("transmit", link.sent_bytes, link.send_errors)].into_iter().flat_map(move |(direction, bytes, errors)| {
                let attributes = [(NETWORK_INTERFACE_NAME, name.as_str()), (NETWORK_IO_DIRECTION, direction)];
                with_attributes(attributes, [Counter.integer(SYSTEM_NETWORK_IO, "By", bytes), Counter.integer(SYSTEM_NETWORK_ERRORS, "{error}", errors)])
            })
        });
        let filesystems = read(&self.filesystems).into_iter().flatten().flat_map(|filesystem| {
            let &Filesystem { capacity_bytes, free_bytes, available_bytes, read_only, .. } = filesystem;
            let used = capacity_bytes.saturating_sub(free_bytes);
            let whole = [UpDownCounter.integer(SYSTEM_FILESYSTEM_LIMIT, "By", capacity_bytes), Gauge.double(SYSTEM_FILESYSTEM_UTILIZATION, "1", filesystem.utilization())];
            let usage = [("used", used), ("free", available_bytes), ("reserved", free_bytes.saturating_sub(available_bytes))]
                .into_iter()
                .flat_map(|(state, bytes)| with_attributes([(SYSTEM_FILESYSTEM_STATE, state)], [UpDownCounter.integer(SYSTEM_FILESYSTEM_USAGE, "By", bytes)]));
            let attributes = [
                (DEVICE_NAME, filesystem.device.clone()),
                (SYSTEM_FILESYSTEM_MOUNTPOINT, filesystem.mount.display().to_string()),
                (SYSTEM_FILESYSTEM_TYPE, filesystem.kind.clone()),
                (SYSTEM_FILESYSTEM_MODE, if read_only { "ro" } else { "rw" }.to_owned()),
            ];
            with_attributes(attributes, chain!(whole, usage))
        });
        let pressure = self.pressure.iter().flat_map(|(resource, pressure)| {
            let (some, full) = match resource {
                PressureResource::Cpu => ("system.cpu.linux.pressure.some_time", None),
                PressureResource::Memory => ("system.memory.linux.pressure.some_time", Some("system.memory.linux.pressure.full_time")),
                PressureResource::Io => ("system.io.linux.pressure.some_time", Some("system.io.linux.pressure.full_time")),
            };
            let (pressure, stalled) = (read(pressure), |record: &PressureRecord| Duration::from_micros(record.total).as_secs_f64());
            let full = full.and_then(|name| Counter.double(name, "s", pressure?.full.as_ref().map(stalled)));
            [Counter.double(some, "s", pressure.map(|pressure| stalled(&pressure.some))), full]
        });
        let booted = uptime.and_then(|elapsed| observed.checked_sub(SignedDuration::try_from_secs_f64(elapsed).ok()?).ok());
        metrics(observed, booted, chain!(whole, modes, load, memory, disks, interfaces, filesystems, pressure))
    }
}
