use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint};
use opentelemetry_semantic_conventions::attribute::{
    CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE, SYSTEM_FILESYSTEM_MOUNTPOINT, SYSTEM_FILESYSTEM_STATE, SYSTEM_FILESYSTEM_TYPE, SYSTEM_MEMORY_STATE,
};
use opentelemetry_semantic_conventions::metric::{
    SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_CPU_TIME, SYSTEM_DISK_IO, SYSTEM_DISK_OPERATIONS, SYSTEM_FILESYSTEM_LIMIT, SYSTEM_FILESYSTEM_USAGE, SYSTEM_MEMORY_LIMIT, SYSTEM_MEMORY_LINUX_AVAILABLE,
    SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION, SYSTEM_NETWORK_ERRORS, SYSTEM_NETWORK_IO, SYSTEM_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

use crate::facts::{Fact, Host};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub fn metrics(&self, observed: Timestamp) -> impl Iterator<Item = Metric> {
        let metric = move |name, unit, instrument: Instrument, points: Vec<(Value, Vec<KeyValue>)>| {
            let series = Series { time: observed, start: None, name, unit };
            series.metric(points.into_iter().map(|(value, attributes)| series.point(value, attributes)).collect::<Vec<NumberDataPoint>>(), instrument)
        };
        let attribute = |key: &'static str, value: &str| KeyValue::new(key, value.to_owned());
        let seconds = Value::AsDouble;
        let memory = read(&self.memory).map(|memory| (memory.total.get(), memory.available));
        let states = || {
            let split = |(total, available): (u64, Option<u64>)| available.map(|bytes| [("used", total.saturating_sub(bytes), total), ("available", bytes, total)]);
            memory.and_then(split).into_iter().flatten()
        };
        let disks = || {
            read(&self.activity.disks).into_iter().flatten().flat_map(|(device, disk)| [("read", disk.read_bytes, disk.reads), ("write", disk.written_bytes, disk.writes)].map(|flow| (device, flow)))
        };
        let interfaces = || {
            let flows = read(&self.activity.interfaces).into_iter().flatten();
            flows.flat_map(|(name, link)| [("receive", link.received_bytes, link.receive_errors), ("transmit", link.sent_bytes, link.send_errors)].map(|flow| (name, flow)))
        };
        let disk = |device: &str, direction| vec![attribute(SYSTEM_DEVICE, device), attribute(DISK_IO_DIRECTION, direction)];
        let link = |name: &str, direction| vec![attribute(NETWORK_INTERFACE_NAME, name), attribute(NETWORK_IO_DIRECTION, direction)];
        let filesystems = || {
            read(&self.activity.filesystems).into_iter().flatten().map(|held| {
                let shared = vec![attribute(SYSTEM_DEVICE, &held.device), attribute(SYSTEM_FILESYSTEM_MOUNTPOINT, &held.mount.display().to_string()), attribute(SYSTEM_FILESYSTEM_TYPE, &held.kind)];
                (held, shared)
            })
        };
        let usage = filesystems().flat_map(|(held, shared)| {
            let reserved = held.capacity_bytes.saturating_sub(held.used_bytes).saturating_sub(held.available_bytes);
            [("used", held.used_bytes), ("free", held.available_bytes), ("reserved", reserved)]
                .map(|(state, bytes)| (number(bytes), [shared.clone(), vec![attribute(SYSTEM_FILESYSTEM_STATE, state)]].concat()))
        });
        let stalls = || {
            let measured = self.pressure.iter().filter_map(|(resource, pressure)| Some((resource, read(pressure)?)));
            measured.flat_map(|(resource, pressure)| [("some", Some(&pressure.some)), ("full", pressure.full.as_ref())].into_iter().filter_map(move |(scope, record)| Some((resource, scope, record?))))
        };
        let stalled = |resource: &dyn core::fmt::Display, scope| vec![KeyValue::new("system.linux.pressure.resource", resource.to_string()), attribute("system.linux.pressure.scope", scope)];
        let averages = stalls().flat_map(|(resource, scope, record)| {
            let windows = [(10_i64, record.avg10), (60, record.avg60), (300, record.avg300)];
            windows.map(|(window, percent)| (Value::AsDouble(f64::from(percent) / 100.0), [stalled(resource, scope), vec![KeyValue::new("system.linux.pressure.window", window)]].concat()))
        });
        [
            metric(SYSTEM_UPTIME, "s", Gauge, read(&self.activity.uptime_seconds).map(|&uptime| (seconds(uptime), Vec::new())).into_iter().collect()),
            metric(SYSTEM_CPU_LOGICAL_COUNT, "{cpu}", UpDownCounter, read(&self.cpus).map(|count| (number(count.get().into()), Vec::new())).into_iter().collect()),
            metric(SYSTEM_CPU_TIME, "s", Counter, read(&self.activity.cpu_seconds).into_iter().flatten().map(|(mode, &spent)| (seconds(spent), vec![attribute(CPU_MODE, mode)])).collect()),
            metric(SYSTEM_MEMORY_LIMIT, "By", UpDownCounter, memory.map(|(total, _)| (number(total), Vec::new())).into_iter().collect()),
            metric(SYSTEM_MEMORY_USAGE, "By", UpDownCounter, states().map(|(state, bytes, _)| (number(bytes), vec![attribute(SYSTEM_MEMORY_STATE, state)])).collect()),
            metric(SYSTEM_MEMORY_UTILIZATION, "1", Gauge, states().map(|(state, bytes, total)| (ratio(bytes, total), vec![attribute(SYSTEM_MEMORY_STATE, state)])).collect()),
            metric(
                SYSTEM_MEMORY_LINUX_AVAILABLE,
                "By",
                UpDownCounter,
                memory.and_then(|(_, available)| available).filter(|_| self.operating_system == oci_spec::image::Os::Linux).map(|bytes| (number(bytes), Vec::new())).into_iter().collect(),
            ),
            metric(SYSTEM_DISK_IO, "By", Counter, disks().map(|(device, (direction, bytes, _))| (number(bytes), disk(device, direction))).collect()),
            metric(SYSTEM_DISK_OPERATIONS, "{operation}", Counter, disks().filter_map(|(device, (direction, _, count))| Some((number(count?), disk(device, direction)))).collect()),
            metric(SYSTEM_NETWORK_IO, "By", Counter, interfaces().map(|(name, (direction, bytes, _))| (number(bytes), link(name, direction))).collect()),
            metric(SYSTEM_NETWORK_ERRORS, "{error}", Counter, interfaces().map(|(name, (direction, _, count))| (number(count), link(name, direction))).collect()),
            metric(SYSTEM_FILESYSTEM_LIMIT, "By", UpDownCounter, filesystems().map(|(held, shared)| (number(held.capacity_bytes), shared)).collect()),
            metric(SYSTEM_FILESYSTEM_USAGE, "By", UpDownCounter, usage.collect()),
            metric(
                "system.linux.pressure.time",
                "s",
                Counter,
                stalls().map(|(resource, scope, record)| (seconds(core::time::Duration::from_micros(record.total).as_secs_f64()), stalled(resource, scope))).collect(),
            ),
            metric("system.linux.pressure.average", "1", Gauge, averages.collect()),
        ]
        .into_iter()
        .flatten()
    }
}

fn read<T>(fact: &Fact<T>) -> Option<&T> { fact.0.as_ref().ok() }

#[expect(clippy::cast_precision_loss, reason = "OTLP holds a fraction as a double")]
fn ratio(bytes: u64, total: u64) -> Value { Value::AsDouble(bytes as f64 / total as f64) }
