use core::time::Duration;

use bollard::models::{ContainerBlkioStatEntry, ContainerNetworkStats, ContainerThrottlingData};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE, SYSTEM_PAGING_FAULT_TYPE};
use opentelemetry_semantic_conventions::metric::{
    CONTAINER_CPU_TIME, CONTAINER_CPU_USAGE, CONTAINER_DISK_IO, CONTAINER_MEMORY_AVAILABLE, CONTAINER_MEMORY_PAGING_FAULTS, CONTAINER_MEMORY_RSS, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET,
    CONTAINER_NETWORK_IO, CONTAINER_UPTIME,
};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{ContainerState, Measurements, Observation, device};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Observation {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let container = self.container.as_ref().ok();
        container.into_iter().flat_map(ContainerState::metrics).chain(self.sample.iter().flatten().flat_map(move |sample| sample.metrics(container)))
    }
}

impl ContainerState {
    fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(|time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let among = |name, unit, key: &'static str, current: &str, states: &[&'static str]| {
                metric(series(name, unit), Instrument::UpDownCounter, states.iter().map(|state| ([KeyValue::new(key, *state)], Some(Value::AsInt((*state == current).into())))))
            };
            let lifecycle = ["created", "running", "paused", "restarting", "removing", "exited", "dead", "stopping", "stopped"];
            let states = [
                among("container.state.status", "{status}", "container.state.status", self.status.as_ref(), &lifecycle),
                self.health.and_then(|health| among("container.state.health.status", "{container}", "container.state.health.state", health.as_ref(), &["starting", "healthy", "unhealthy"])),
            ];
            let readings = [
                ("container.restarts", "{restarts}", Instrument::Counter, self.restarts.map(Value::AsInt)),
                ("container.cpu.limit", "{cpus}", Instrument::Gauge, self.cpu_limit.map(Value::AsDouble)),
                ("container.memory.usage.limit", "By", Instrument::UpDownCounter, self.memory_limit_bytes.map(number)),
                ("container.pids.limit", "{pids}", Instrument::UpDownCounter, self.task_limit.map(number)),
            ];
            readings.into_iter().filter_map(move |(name, unit, instrument, value)| series(name, unit).reading(value?, instrument)).chain(states.into_iter().flatten())
        })
    }
}

impl Measurements {
    fn metrics(&self, container: Option<&ContainerState>) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let started = container.and_then(|held| held.started).filter(|at| *at < self.time);
            let series = move |name, unit| Series { time, start: 0, name, unit }.since(started);
            let seconds = |nanos: Option<u64>| nanos.map(|nanos| Value::AsDouble(Duration::from_nanos(nanos).as_secs_f64()));
            let throttling = |count: fn(&ContainerThrottlingData) -> Option<u64>| self.throttling.as_ref().and_then(count).map(number);
            let available = container.and_then(|held| held.memory_limit_bytes).zip(self.working_set_bytes).map(|(limit, used)| limit.saturating_sub(used));
            let cores = |cores: Option<f64>| cores.map(Value::AsDouble);
            let split = |whole, instrument, key: &'static str, parts: [(&'static str, Option<Value>); 2]| metric(whole, instrument, parts.map(|(part, value)| ([KeyValue::new(key, part)], value)));
            let network = |name, unit, counts: fn(&ContainerNetworkStats) -> [(&'static str, Option<u64>); 2]| {
                let points = self.networks.iter().flatten().flat_map(move |(interface, io)| {
                    counts(io).map(|(direction, count)| ([KeyValue::new(NETWORK_INTERFACE_NAME, interface.clone()), KeyValue::new(NETWORK_IO_DIRECTION, direction)], count.map(number)))
                });
                metric(series(name, unit).since(None), Instrument::Counter, points)
            };
            let disk = |name, unit, rows: &Option<Vec<ContainerBlkioStatEntry>>| {
                let points = rows.iter().flatten().filter_map(|row| Some(([KeyValue::new(SYSTEM_DEVICE, device(row)?), KeyValue::new(DISK_IO_DIRECTION, row.op.clone()?)], row.value.map(number))));
                metric(series(name, unit), Instrument::Counter, points)
            };
            let attributed = [
                split(series(CONTAINER_CPU_TIME, "s"), Instrument::Counter, CPU_MODE, [("user", seconds(self.cpu_user_ns)), ("system", seconds(self.cpu_system_ns))]),
                split(series(CONTAINER_CPU_USAGE, "{cpu}").since(self.cores_since), Instrument::Gauge, CPU_MODE, [("user", cores(self.user_cores)), ("system", cores(self.system_cores))]),
                split(
                    series(CONTAINER_MEMORY_PAGING_FAULTS, "{fault}"),
                    Instrument::Counter,
                    SYSTEM_PAGING_FAULT_TYPE,
                    [("minor", self.minor_faults.map(number)), ("major", self.major_faults.map(number))],
                ),
                network(CONTAINER_NETWORK_IO, "By", |io| [("receive", io.rx_bytes), ("transmit", io.tx_bytes)]),
                network("container.network.packet.count", "{packet}", |io| [("receive", io.rx_packets), ("transmit", io.tx_packets)]),
                network("container.network.packet.dropped", "{packet}", |io| [("receive", io.rx_dropped), ("transmit", io.tx_dropped)]),
                disk(CONTAINER_DISK_IO, "By", &self.disk_bytes),
                disk("container.disk.operations", "{operation}", &self.disk_operations),
            ];
            let readings = [
                (CONTAINER_UPTIME, "s", Instrument::Gauge, started.map(|at| Value::AsDouble(self.time.duration_since(at).as_secs_f64()))),
                ("container.cpu.logical.count", "{cpus}", Instrument::Gauge, self.online_cpus.map(|count| Value::AsInt(count.into()))),
                ("container.cpu.throttling_data.periods", "{periods}", Instrument::Counter, throttling(|data| data.periods)),
                ("container.cpu.throttling_data.throttled_periods", "{periods}", Instrument::Counter, throttling(|data| data.throttled_periods)),
                ("container.cpu.throttling_data.throttled_time", "ns", Instrument::Counter, throttling(|data| data.throttled_time)),
                (CONTAINER_MEMORY_USAGE, "By", Instrument::UpDownCounter, self.memory_bytes.map(number)),
                (CONTAINER_MEMORY_WORKING_SET, "By", Instrument::UpDownCounter, self.working_set_bytes.map(number)),
                (CONTAINER_MEMORY_RSS, "By", Instrument::UpDownCounter, self.rss_bytes.map(number)),
                (CONTAINER_MEMORY_AVAILABLE, "By", Instrument::UpDownCounter, available.map(number)),
                ("container.memory.fails", "{fails}", Instrument::Counter, self.memory_limit_hits.map(number)),
                ("container.pids.count", "{pids}", Instrument::UpDownCounter, self.tasks.map(number)),
            ];
            readings.into_iter().filter_map(move |(name, unit, instrument, value)| series(name, unit).reading(value?, instrument)).chain(attributed.into_iter().flatten())
        })
    }
}

fn metric<const N: usize>(series: Series, instrument: Instrument, points: impl IntoIterator<Item = ([KeyValue; N], Option<Value>)>) -> Option<Metric> {
    series.metric(points.into_iter().filter_map(|(attributes, value)| Some(series.point(value?, attributes))).collect(), instrument)
}
