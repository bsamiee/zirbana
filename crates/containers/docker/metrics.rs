use core::time::Duration;

use bollard::models::ContainerThrottlingData;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint};
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE, SYSTEM_PAGING_FAULT_TYPE};
use opentelemetry_semantic_conventions::metric::{
    CONTAINER_CPU_TIME, CONTAINER_CPU_USAGE, CONTAINER_DISK_IO, CONTAINER_MEMORY_AVAILABLE, CONTAINER_MEMORY_PAGING_FAULTS, CONTAINER_MEMORY_RSS, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET,
    CONTAINER_NETWORK_IO, CONTAINER_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use crate::statistics::{ContainerState, ContainerUsage, Cores, Measurements, device};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ContainerUsage {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let container = self.container.as_ref().ok();
        metrics(container.into_iter().flat_map(ContainerState::points).chain(self.sample.iter().flatten().flat_map(|sample| sample.points(container)))).into_iter()
    }
}

impl ContainerState {
    fn points(&self) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        let series = |name, unit, instrument| Series { time: self.time, start: None, name, unit, instrument };
        let lifecycle = series("container.state.status", "{status}", UpDownCounter).states(
            "container.state.status",
            &["created", "running", "paused", "restarting", "removing", "exited", "dead", "stopping", "stopped"],
            [self.status.as_ref()],
        );
        let health = self
            .health
            .as_ref()
            .map(|health| series("container.state.health.status", "{container}", UpDownCounter).states("container.state.health.state", &["starting", "healthy", "unhealthy"], [health.as_ref()]));
        let readings = [
            ("container.restarts", "{restarts}", Counter, self.restarts.map(Value::AsInt)),
            ("container.cpu.limit", "{cpu}", Gauge, self.cpu_limit.map(Value::AsDouble)),
            ("container.memory.usage.limit", "By", UpDownCounter, self.memory_limit_bytes.map(number)),
            ("container.pids.limit", "{pids}", UpDownCounter, self.task_limit.map(number)),
        ];
        readings.into_iter().filter_map(move |(name, unit, instrument, value)| Some(series(name, unit, instrument).point(value?, []))).chain(lifecycle).chain(health.into_iter().flatten())
    }
}

impl Measurements {
    fn points(&self, container: Option<&ContainerState>) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        let started = container.and_then(|held| held.started).filter(|at| *at < self.time);
        let time = self.time;
        let series = move |name, unit, instrument| Series { time, start: started, name, unit, instrument };
        let seconds = |nanos: Option<u64>| nanos.map(|nanos| Value::AsDouble(Duration::from_nanos(nanos).as_secs_f64()));
        let throttling = |count: fn(&ContainerThrottlingData) -> Option<u64>| self.throttling.as_ref().and_then(count).map(number);
        let available = container.and_then(|held| held.memory_limit_bytes).zip(self.working_set_bytes).map(|(limit, used)| limit.saturating_sub(used));
        let cores = |part: fn(Cores) -> Option<f64>| self.cores.and_then(part).map(Value::AsDouble);
        let window = Series { start: self.cores.map(|used| used.since), ..series(CONTAINER_CPU_USAGE, "{cpu}", Gauge) };
        let (spent, faults) = (series(CONTAINER_CPU_TIME, "s", Counter), series(CONTAINER_MEMORY_PAGING_FAULTS, "{fault}", Counter));
        let split = [
            (spent, CPU_MODE, "user", seconds(self.cpu.usage_in_usermode)),
            (spent, CPU_MODE, "system", seconds(self.cpu.usage_in_kernelmode)),
            (window, CPU_MODE, "user", cores(|cores| cores.user)),
            (window, CPU_MODE, "system", cores(|cores| cores.system)),
            (faults, SYSTEM_PAGING_FAULT_TYPE, "minor", self.minor_faults.map(number)),
            (faults, SYSTEM_PAGING_FAULT_TYPE, "major", self.major_faults.map(number)),
        ];
        let split = split.into_iter().filter_map(|(whole, key, part, value)| Some(whole.point(value?, [KeyValue::new(key, part)])));
        let networks = self.networks.iter().flatten().flat_map(move |(interface, io)| {
            let directions = [("receive", io.rx_bytes, io.rx_packets, io.rx_dropped), ("transmit", io.tx_bytes, io.tx_packets, io.tx_dropped)];
            directions.into_iter().flat_map(move |(direction, bytes, packets, dropped)| {
                [(CONTAINER_NETWORK_IO, "By", bytes), ("container.network.packet.count", "{packet}", packets), ("container.network.packet.dropped", "{packet}", dropped)].into_iter().filter_map(
                    move |(name, unit, count)| {
                        let attributes = [KeyValue::new(NETWORK_INTERFACE_NAME, interface.clone()), KeyValue::new(NETWORK_IO_DIRECTION, direction)];
                        Some(series(name, unit, Counter).point(number(count?), attributes))
                    },
                )
            })
        });
        let transfers = self.disk_bytes.iter().flatten().filter_map(move |row| {
            let attributes = [KeyValue::new(SYSTEM_DEVICE, device(row)?), KeyValue::new(DISK_IO_DIRECTION, row.op.clone()?)];
            Some(series(CONTAINER_DISK_IO, "By", Counter).point(number(row.value?), attributes))
        });
        let readings = [
            (CONTAINER_UPTIME, "s", Gauge, started.map(|at| Value::AsDouble(self.time.duration_since(at).as_secs_f64()))),
            ("container.cpu.logical.count", "{cpu}", Gauge, self.online_cpus.map(|count| Value::AsInt(count.into()))),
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
        let readings = readings.into_iter().filter_map(move |(name, unit, instrument, value)| Some(series(name, unit, instrument).point(value?, [])));
        readings.chain(split).chain(networks).chain(transfers)
    }
}
