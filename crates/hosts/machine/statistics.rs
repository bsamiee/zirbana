use core::fmt::Display;
use core::iter;
use core::time::Duration;

use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Os;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{
    CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE, SYSTEM_FILESYSTEM_MOUNTPOINT, SYSTEM_FILESYSTEM_STATE, SYSTEM_FILESYSTEM_TYPE, SYSTEM_MEMORY_STATE,
};
use opentelemetry_semantic_conventions::metric::{
    SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_CPU_TIME, SYSTEM_DISK_IO, SYSTEM_DISK_OPERATIONS, SYSTEM_FILESYSTEM_LIMIT, SYSTEM_FILESYSTEM_USAGE, SYSTEM_MEMORY_LIMIT, SYSTEM_MEMORY_LINUX_AVAILABLE,
    SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION, SYSTEM_NETWORK_ERRORS, SYSTEM_NETWORK_IO, SYSTEM_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

use crate::facts::{Fact, Host, Memory};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub fn metrics(&self, observed: Timestamp) -> impl Iterator<Item = Metric> {
        fn read<T>(fact: &Fact<T>) -> impl Iterator<Item = &T> { fact.0.iter() }
        fn attribute(key: &'static str, value: impl Display) -> KeyValue { KeyValue::new(key, value.to_string()) }

        let uptime = read(&self.activity.uptime_seconds).map(|&uptime| (SYSTEM_UPTIME, "s", Gauge, Value::AsDouble(uptime), Vec::new()));
        let cpus = read(&self.cpus).map(|count| (SYSTEM_CPU_LOGICAL_COUNT, "{cpu}", UpDownCounter, number(count.get().into()), Vec::new()));
        let modes = read(&self.activity.cpu_seconds).flatten().map(|(mode, &spent)| (SYSTEM_CPU_TIME, "s", Counter, Value::AsDouble(spent), vec![attribute(CPU_MODE, mode)]));
        let memory = read(&self.memory).flat_map(|&Memory { total, available }| {
            let states = available.into_iter().flat_map(move |bytes| [("used", total.get().saturating_sub(bytes)), ("available", bytes)]).flat_map(move |(state, bytes)| {
                let attributes = vec![attribute(SYSTEM_MEMORY_STATE, state)];
                [(SYSTEM_MEMORY_USAGE, "By", UpDownCounter, number(bytes), attributes.clone()), (SYSTEM_MEMORY_UTILIZATION, "1", Gauge, ratio(bytes, total.get()), attributes)]
            });
            let linux = available.filter(|_| self.operating_system == Os::Linux).map(|bytes| (SYSTEM_MEMORY_LINUX_AVAILABLE, "By", UpDownCounter, number(bytes), Vec::new()));
            iter::once((SYSTEM_MEMORY_LIMIT, "By", UpDownCounter, number(total.get()), Vec::new())).chain(states).chain(linux)
        });
        let disks = read(&self.activity.disks).flatten().flat_map(|(device, disk)| {
            [("read", disk.read_bytes, disk.reads), ("write", disk.written_bytes, disk.writes)].into_iter().flat_map(move |(direction, bytes, count)| {
                let attributes = vec![attribute(SYSTEM_DEVICE, device), attribute(DISK_IO_DIRECTION, direction)];
                iter::once((SYSTEM_DISK_IO, "By", Counter, number(bytes), attributes.clone())).chain(count.map(|count| (SYSTEM_DISK_OPERATIONS, "{operation}", Counter, number(count), attributes)))
            })
        });
        let interfaces = read(&self.activity.interfaces).flatten().flat_map(|(name, link)| {
            [("receive", link.received_bytes, link.receive_errors), ("transmit", link.sent_bytes, link.send_errors)].into_iter().flat_map(move |(direction, bytes, errors)| {
                let attributes = vec![attribute(NETWORK_INTERFACE_NAME, name), attribute(NETWORK_IO_DIRECTION, direction)];
                [(SYSTEM_NETWORK_IO, "By", Counter, number(bytes), attributes.clone()), (SYSTEM_NETWORK_ERRORS, "{error}", Counter, number(errors), attributes)]
            })
        });
        let filesystems = read(&self.activity.filesystems).flatten().flat_map(|held| {
            let shared = vec![attribute(SYSTEM_DEVICE, &held.device), attribute(SYSTEM_FILESYSTEM_MOUNTPOINT, held.mount.display()), attribute(SYSTEM_FILESYSTEM_TYPE, &held.kind)];
            let reserved = held.capacity_bytes.saturating_sub(held.used_bytes).saturating_sub(held.available_bytes);
            let usage = [("used", held.used_bytes), ("free", held.available_bytes), ("reserved", reserved)]
                .map(|(state, bytes)| (SYSTEM_FILESYSTEM_USAGE, "By", UpDownCounter, number(bytes), [shared.clone(), vec![attribute(SYSTEM_FILESYSTEM_STATE, state)]].concat()));
            iter::once((SYSTEM_FILESYSTEM_LIMIT, "By", UpDownCounter, number(held.capacity_bytes), shared)).chain(usage)
        });
        let pressure = self.pressure.iter().flat_map(|(resource, pressure)| read(pressure).map(move |pressure| (resource, pressure))).flat_map(|(resource, pressure)| {
            let scopes = iter::once(("some", &pressure.some)).chain(pressure.full.as_ref().map(|record| ("full", record)));
            scopes.flat_map(move |(scope, record)| {
                let stalled = vec![attribute("system.linux.pressure.resource", resource), attribute("system.linux.pressure.scope", scope)];
                let averages = [(10_i64, record.avg10), (60, record.avg60), (300, record.avg300)].map(|(window, percent)| {
                    let attributes = [stalled.clone(), vec![KeyValue::new("system.linux.pressure.window", window)]].concat();
                    ("system.linux.pressure.average", "1", Gauge, Value::AsDouble(f64::from(percent) / 100.0), attributes)
                });
                let time = Value::AsDouble(Duration::from_micros(record.total).as_secs_f64());
                iter::once(("system.linux.pressure.time", "s", Counter, time, stalled)).chain(averages)
            })
        });
        let points = uptime.chain(cpus).chain(modes).chain(memory).chain(disks).chain(interfaces).chain(filesystems).chain(pressure).collect::<Vec<_>>();
        let metrics = points.iter().map(|&(name, unit, instrument, ..)| (Series { time: observed, start: None, name, unit }, instrument)).unique_by(|(series, _)| series.name);
        let metrics = metrics.filter_map(|(series, instrument)| {
            let named = points.iter().filter(|(name, ..)| *name == series.name);
            series.metric(named.map(|(.., value, attributes)| series.point(*value, attributes.iter().cloned())).collect(), instrument)
        });
        metrics.collect::<Vec<_>>().into_iter()
    }
}

#[expect(clippy::cast_precision_loss, reason = "OTLP holds a fraction as a double")]
fn ratio(bytes: u64, total: u64) -> Value { Value::AsDouble(bytes as f64 / total as f64) }
