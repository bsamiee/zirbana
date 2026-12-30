use core::{fmt::Display, iter, time::Duration};

use jiff::{SignedDuration, Timestamp};
use oci_spec::image::Os;
use opentelemetry::KeyValue;
use opentelemetry_proto::{tonic::metrics::v1::Metric, tonic::metrics::v1::number_data_point::Value};
use opentelemetry_semantic_conventions::attribute::{
    CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_FILESYSTEM_MODE, SYSTEM_FILESYSTEM_MOUNTPOINT, SYSTEM_FILESYSTEM_STATE, SYSTEM_FILESYSTEM_TYPE,
    SYSTEM_MEMORY_STATE, SYSTEM_PAGING_STATE,
};
use opentelemetry_semantic_conventions::metric::{
    SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_CPU_TIME, SYSTEM_DISK_IO, SYSTEM_DISK_OPERATIONS, SYSTEM_FILESYSTEM_LIMIT, SYSTEM_FILESYSTEM_USAGE, SYSTEM_FILESYSTEM_UTILIZATION, SYSTEM_MEMORY_LIMIT,
    SYSTEM_MEMORY_LINUX_AVAILABLE, SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION, SYSTEM_NETWORK_ERRORS, SYSTEM_NETWORK_IO, SYSTEM_PAGING_USAGE, SYSTEM_PAGING_UTILIZATION, SYSTEM_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use super::{Fact, Host, Memory, PressureResource};

// --- [VALUES] --------------------------------------------------------------------------

const DEVICE_NAME: &str = "system.device.name";
const DEVICE_NUMBER: &str = "system.device.number";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub fn metrics(&self, observed: Timestamp) -> impl Iterator<Item = Metric> {
        fn read<T>(fact: &Fact<T>) -> impl Iterator<Item = &T> { fact.0.iter() }
        fn attribute(key: &'static str, value: impl Display) -> KeyValue { KeyValue::new(key, value.to_string()) }

        let uptime = read(&self.activity.uptime_seconds).map(|&uptime| (SYSTEM_UPTIME, "s", Gauge, Value::AsDouble(uptime), Vec::new()));
        let cpus = read(&self.cpus).map(|count| (SYSTEM_CPU_LOGICAL_COUNT, "{cpu}", UpDownCounter, number(count.get().into()), Vec::new()));
        let modes = read(&self.activity.cpu_seconds).flatten().map(|(mode, &spent)| (SYSTEM_CPU_TIME, "s", Counter, Value::AsDouble(spent), vec![attribute(CPU_MODE, mode)]));
        let load = read(&self.load)
            .flat_map(|&load| iter::zip(["system.cpu.load_average.1m", "system.cpu.load_average.5m", "system.cpu.load_average.15m"], load))
            .map(|(name, load)| (name, "{thread}", Gauge, Value::AsDouble(load.into()), Vec::new()));
        let capacity_metrics = |[usage, utilization, key]: [&'static str; 3], total: u64, state: &'static str, available: u64| {
            [("used", total.saturating_sub(available)), (state, available)].into_iter().flat_map(move |(state, bytes)| {
                let attributes = vec![attribute(key, state)];
                [(usage, "By", UpDownCounter, number(bytes), attributes.clone()), (utilization, "1", Gauge, ratio(bytes, total), attributes)]
            })
        };
        let memory = read(&self.memory).flat_map(|&Memory { total, available, swap }| {
            let memory = available.map(|available| capacity_metrics([SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION, SYSTEM_MEMORY_STATE], total.get(), "available", available));
            let paging = swap.map(|swap| capacity_metrics([SYSTEM_PAGING_USAGE, SYSTEM_PAGING_UTILIZATION, SYSTEM_PAGING_STATE], swap.total.get(), "free", swap.free));
            let linux = available.filter(|_| self.operating_system == Os::Linux).map(|bytes| (SYSTEM_MEMORY_LINUX_AVAILABLE, "By", UpDownCounter, number(bytes), Vec::new()));
            iter::once((SYSTEM_MEMORY_LIMIT, "By", UpDownCounter, number(total.get()), Vec::new())).chain([memory, paging].into_iter().flatten().flatten()).chain(linux)
        });
        let disks = read(&self.activity.disks).flatten().flat_map(|(device, disk)| {
            [("read", disk.read_bytes, disk.reads), ("write", disk.written_bytes, disk.writes)].into_iter().flat_map(move |(direction, bytes, count)| {
                let numbered = disk.number.as_ref().map(|number| attribute(DEVICE_NUMBER, number));
                let attributes = [attribute(DEVICE_NAME, device), attribute(DISK_IO_DIRECTION, direction)].into_iter().chain(numbered).collect::<Vec<_>>();
                iter::once((SYSTEM_DISK_IO, "By", Counter, number(bytes), attributes.clone())).chain(count.map(|count| (SYSTEM_DISK_OPERATIONS, "{operation}", Counter, number(count), attributes)))
            })
        });
        let interfaces = read(&self.activity.interfaces).flatten().flat_map(|(name, link)| {
            [("receive", link.received_bytes, link.receive_errors), ("transmit", link.sent_bytes, link.send_errors)].into_iter().flat_map(move |(direction, bytes, errors)| {
                let attributes = vec![attribute(NETWORK_INTERFACE_NAME, name), attribute(NETWORK_IO_DIRECTION, direction)];
                [(SYSTEM_NETWORK_IO, "By", Counter, number(bytes), attributes.clone()), (SYSTEM_NETWORK_ERRORS, "{error}", Counter, number(errors), attributes)]
            })
        });
        let filesystems = read(&self.activity.filesystems).flatten().flat_map(|filesystem| {
            let shared = vec![
                attribute(DEVICE_NAME, &filesystem.device),
                attribute(SYSTEM_FILESYSTEM_MOUNTPOINT, filesystem.mount.display()),
                attribute(SYSTEM_FILESYSTEM_TYPE, &filesystem.kind),
                attribute(SYSTEM_FILESYSTEM_MODE, if filesystem.read_only { "ro" } else { "rw" }),
            ];
            let (used, reserved) = (filesystem.capacity_bytes.saturating_sub(filesystem.free_bytes), filesystem.free_bytes.saturating_sub(filesystem.available_bytes));
            let usage = [("used", used), ("free", filesystem.available_bytes), ("reserved", reserved)].map(|(state, bytes)| {
                let attributes = shared.iter().cloned().chain([attribute(SYSTEM_FILESYSTEM_STATE, state)]).collect();
                (SYSTEM_FILESYSTEM_USAGE, "By", UpDownCounter, number(bytes), attributes)
            });
            let utilization = (filesystem.capacity_bytes > 0).then(|| (SYSTEM_FILESYSTEM_UTILIZATION, "1", Gauge, ratio(used, filesystem.capacity_bytes), shared.clone()));
            iter::once((SYSTEM_FILESYSTEM_LIMIT, "By", UpDownCounter, number(filesystem.capacity_bytes), shared)).chain(usage).chain(utilization)
        });
        let pressure = self.pressure.iter().flat_map(|(resource, pressure)| {
            let (some, full) = match resource {
                PressureResource::Cpu => ("system.cpu.linux.pressure.some_time", None),
                PressureResource::Memory => ("system.memory.linux.pressure.some_time", Some("system.memory.linux.pressure.full_time")),
                PressureResource::Io => ("system.io.linux.pressure.some_time", Some("system.io.linux.pressure.full_time")),
            };
            read(pressure).flat_map(move |pressure| iter::once((some, &pressure.some)).chain(full.zip(pressure.full.as_ref())))
        });
        let pressure = pressure.map(|(name, record)| (name, "s", Counter, Value::AsDouble(Duration::from_micros(record.total).as_secs_f64()), Vec::new()));
        let booted = read(&self.activity.uptime_seconds).find_map(|&elapsed| observed.checked_sub(SignedDuration::try_from_secs_f64(elapsed).ok()?).ok());
        let points = uptime.chain(cpus).chain(modes).chain(load).chain(memory).chain(disks).chain(interfaces).chain(filesystems).chain(pressure);
        let points =
            points.map(|(name, unit, instrument, value, attributes)| Series { time: observed, start: booted.filter(|_| instrument == Counter), name, unit, instrument }.point(value, attributes));
        metrics(points).into_iter()
    }
}

#[expect(clippy::cast_precision_loss, reason = "OTLP holds a fraction as a double")]
fn ratio(bytes: u64, total: u64) -> Value { Value::AsDouble(bytes as f64 / total as f64) }
