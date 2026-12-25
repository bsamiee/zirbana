use core::time::Duration;

use bollard::models::{ContainerNetworkStats, ContainerStateStatusEnum, ContainerThrottlingData, HealthStatusEnum};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE, SYSTEM_PAGING_FAULT_TYPE};
use opentelemetry_semantic_conventions::metric::{
    CONTAINER_CPU_TIME, CONTAINER_CPU_USAGE, CONTAINER_DISK_IO, CONTAINER_MEMORY_AVAILABLE, CONTAINER_MEMORY_PAGING_FAULTS, CONTAINER_MEMORY_RSS, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET,
    CONTAINER_NETWORK_IO, CONTAINER_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

use crate::statistics::{ContainerState, ContainerUsage, Cores, Measurements, device};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ContainerUsage {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let container = self.container.as_ref().ok();
        container.into_iter().flat_map(ContainerState::metrics).chain(self.sample.iter().flatten().flat_map(move |sample| sample.metrics(container)))
    }
}

impl ContainerState {
    fn metrics(&self) -> impl Iterator<Item = Metric> {
        const STATUSES: &[ContainerStateStatusEnum] = &[
            ContainerStateStatusEnum::CREATED,
            ContainerStateStatusEnum::RUNNING,
            ContainerStateStatusEnum::PAUSED,
            ContainerStateStatusEnum::RESTARTING,
            ContainerStateStatusEnum::REMOVING,
            ContainerStateStatusEnum::EXITED,
            ContainerStateStatusEnum::DEAD,
        ];
        const HEALTH: &[HealthStatusEnum] = &[HealthStatusEnum::STARTING, HealthStatusEnum::HEALTHY, HealthStatusEnum::UNHEALTHY];
        let series = |name, unit| Series { time: self.time, start: None, name, unit };
        let states = [
            one_of(series("container.state.status", "{status}"), "container.state.status", &self.status, STATUSES),
            self.health.as_ref().and_then(|health| one_of(series("container.state.health.status", "{container}"), "container.state.health.state", health, HEALTH)),
        ];
        let readings = [
            ("container.restarts", "{restarts}", Counter, self.restarts.map(Value::AsInt)),
            ("container.cpu.limit", "{cpus}", Gauge, self.cpu_limit.map(Value::AsDouble)),
            ("container.memory.usage.limit", "By", UpDownCounter, self.memory_limit_bytes.map(number)),
            ("container.pids.limit", "{pids}", UpDownCounter, self.task_limit.map(number)),
        ];
        readings.into_iter().filter_map(move |(name, unit, instrument, value)| series(name, unit).reading(value?, instrument)).chain(states.into_iter().flatten())
    }
}

impl Measurements {
    fn metrics(&self, container: Option<&ContainerState>) -> impl Iterator<Item = Metric> {
        let time = self.time;
        let started = container.and_then(|held| held.started).filter(|at| *at < time);
        let available = container.and_then(|held| held.memory_limit_bytes).zip(self.working_set_bytes).map(|(limit, used)| limit.saturating_sub(used));
        let series = move |name, unit| Series { time, start: started, name, unit };
        let seconds = |nanos: Option<u64>| nanos.map(|nanos| Value::AsDouble(Duration::from_nanos(nanos).as_secs_f64()));
        let cores = |part: fn(Cores) -> Option<f64>| self.cores.and_then(part).map(Value::AsDouble);
        let throttling = |count: fn(&ContainerThrottlingData) -> Option<u64>| self.throttling.as_ref().and_then(count).map(number);
        let network = |name, unit, counts: fn(&ContainerNetworkStats) -> [(&'static str, Option<u64>); 2]| {
            let points = self.networks.iter().flatten().flat_map(move |(interface, io)| {
                counts(io).map(|(direction, count)| ([KeyValue::new(NETWORK_INTERFACE_NAME, interface.clone()), KeyValue::new(NETWORK_IO_DIRECTION, direction)], count.map(number)))
            });
            metric(series(name, unit), Counter, points)
        };
        let transfers =
            self.disk_bytes.iter().flatten().filter_map(|row| Some(([KeyValue::new(SYSTEM_DEVICE, device(row)?), KeyValue::new(DISK_IO_DIRECTION, row.op.clone()?)], row.value.map(number))));
        let window = Series { start: self.cores.map(|used| used.since), ..series(CONTAINER_CPU_USAGE, "{cpu}") };
        let faults = [("minor", self.minor_faults.map(number)), ("major", self.major_faults.map(number))];
        let attributed = [
            split(series(CONTAINER_CPU_TIME, "s"), Counter, CPU_MODE, [("user", seconds(self.cpu.usage_in_usermode)), ("system", seconds(self.cpu.usage_in_kernelmode))]),
            split(window, Gauge, CPU_MODE, [("user", cores(|cores| cores.user)), ("system", cores(|cores| cores.system))]),
            split(series(CONTAINER_MEMORY_PAGING_FAULTS, "{fault}"), Counter, SYSTEM_PAGING_FAULT_TYPE, faults),
            network(CONTAINER_NETWORK_IO, "By", |io| [("receive", io.rx_bytes), ("transmit", io.tx_bytes)]),
            network("container.network.packet.count", "{packet}", |io| [("receive", io.rx_packets), ("transmit", io.tx_packets)]),
            network("container.network.packet.dropped", "{packet}", |io| [("receive", io.rx_dropped), ("transmit", io.tx_dropped)]),
            metric(series(CONTAINER_DISK_IO, "By"), Counter, transfers),
        ];
        let readings = [
            (CONTAINER_UPTIME, "s", Gauge, started.map(|at| Value::AsDouble(time.duration_since(at).as_secs_f64()))),
            ("container.cpu.logical.count", "{cpus}", Gauge, self.online_cpus.map(|count| Value::AsInt(count.into()))),
            ("container.cpu.throttling_data.periods", "{periods}", Counter, throttling(|data| data.periods)),
            ("container.cpu.throttling_data.throttled_periods", "{periods}", Counter, throttling(|data| data.throttled_periods)),
            ("container.cpu.throttling_data.throttled_time", "ns", Counter, throttling(|data| data.throttled_time)),
            (CONTAINER_MEMORY_USAGE, "By", UpDownCounter, self.memory_bytes.map(number)),
            (CONTAINER_MEMORY_WORKING_SET, "By", UpDownCounter, self.working_set_bytes.map(number)),
            (CONTAINER_MEMORY_RSS, "By", UpDownCounter, self.rss_bytes.map(number)),
            (CONTAINER_MEMORY_AVAILABLE, "By", UpDownCounter, available.map(number)),
            ("container.memory.fails", "{fails}", Counter, self.memory_limit_hits.map(number)),
            ("container.pids.count", "{pids}", UpDownCounter, self.tasks.map(number)),
        ];
        readings.into_iter().filter_map(move |(name, unit, instrument, value)| series(name, unit).reading(value?, instrument)).chain(attributed.into_iter().flatten())
    }
}

fn one_of<S: AsRef<str> + PartialEq>(series: Series, key: &'static str, current: &S, known: &'static [S]) -> Option<Metric> {
    metric(series, UpDownCounter, known.iter().map(|state| ([KeyValue::new(key, state.as_ref())], Some(Value::AsInt((state == current).into())))))
}

fn split(series: Series, instrument: Instrument, key: &'static str, parts: [(&'static str, Option<Value>); 2]) -> Option<Metric> {
    metric(series, instrument, parts.map(|(part, value)| ([KeyValue::new(key, part)], value)))
}

fn metric<const N: usize>(series: Series, instrument: Instrument, points: impl IntoIterator<Item = ([KeyValue; N], Option<Value>)>) -> Option<Metric> {
    series.metric(points.into_iter().filter_map(|(attributes, value)| Some(series.point(value?, attributes))).collect(), instrument)
}
