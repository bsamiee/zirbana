use core::time::Duration;

use bollard::models::ContainerThrottlingData;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint};
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_PAGING_FAULT_TYPE};
use opentelemetry_semantic_conventions::metric::{
    CONTAINER_CPU_TIME, CONTAINER_CPU_USAGE, CONTAINER_DISK_IO, CONTAINER_MEMORY_AVAILABLE, CONTAINER_MEMORY_RSS, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET, CONTAINER_NETWORK_IO,
    CONTAINER_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Observation, Series, metrics, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{ContainerState, ContainerUsage, Measurements, Memory, device_number};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ContainerUsage {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let container = self.container.as_ref().ok();
        metrics(container.into_iter().flat_map(ContainerState::points).chain(self.sample.iter().flatten().flat_map(|sample| sample.points(container)))).into_iter()
    }
}

impl ContainerState {
    fn points(&self) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        let observation = Observation { time: self.time, start: None };
        let readings = observation.points([], [
            ("container.restarts", "{restart}", Counter, Some(number(self.restarts))),
            ("container.cpu.limit", "{cpu}", Gauge, self.cpu_limit.map(Value::AsDouble)),
            ("container.memory.usage.limit", "By", UpDownCounter, self.memory_limit_bytes.map(number)),
            ("container.pids.limit", "{pid}", UpDownCounter, self.task_limit.map(number)),
        ]);
        let lifecycle = observation
            .states("container.state.status", "{container}", "container.state.status", &["created", "running", "paused", "restarting", "removing", "exited", "dead"], [self.status.as_ref()]);
        let health = self
            .health
            .iter()
            .flat_map(move |health| observation.states("container.state.health.status", "{container}", "container.state.health.state", &["starting", "healthy", "unhealthy"], [health.as_ref()]));
        readings.chain(lifecycle).chain(health)
    }
}

impl Measurements {
    #[expect(clippy::literal_string_with_formatting_args, reason = "The braces are part of a unit")]
    fn points(&self, container: Option<&ContainerState>) -> impl Iterator<Item = (Series, NumberDataPoint)> {
        let started = container.and_then(|held| held.started).filter(|at| *at < self.time);
        let observation = Observation { time: self.time, start: started };
        let seconds = |nanos: Option<u64>| nanos.map(|nanos| Value::AsDouble(Duration::from_nanos(nanos).as_secs_f64()));
        let throttling = |count: fn(&ContainerThrottlingData) -> Option<u64>| self.throttling.as_ref().and_then(count).map(number);
        let memory = |count: fn(&Memory) -> Option<u64>| self.memory.as_ref().and_then(count);
        let working_set = memory(|memory| memory.working_set_bytes);
        let available = container.and_then(|held| held.memory_limit_bytes).zip(working_set).map(|(limit, used)| limit.saturating_sub(used));
        let whole = observation.points([], [
            (CONTAINER_UPTIME, "s", Gauge, started.map(|at| Value::AsDouble(self.time.duration_since(at).as_secs_f64()))),
            ("container.cpu.logical.count", "{cpu}", Gauge, self.online_cpus.map(|count| Value::AsInt(count.into()))),
            ("container.cpu.throttling_data.periods", "{period}", Counter, throttling(|data| data.periods)),
            ("container.cpu.throttling_data.throttled_periods", "{period}", Counter, throttling(|data| data.throttled_periods)),
            ("container.cpu.throttling_data.throttled_time", "ns", Counter, throttling(|data| data.throttled_time)),
            (CONTAINER_MEMORY_USAGE, "By", UpDownCounter, memory(|memory| Some(memory.used_bytes)).map(number)),
            (CONTAINER_MEMORY_WORKING_SET, "By", UpDownCounter, working_set.map(number)),
            (CONTAINER_MEMORY_RSS, "By", UpDownCounter, memory(|memory| memory.anonymous_bytes).map(number)),
            (CONTAINER_MEMORY_AVAILABLE, "By", UpDownCounter, available.map(number)),
            ("container.memory.fails", "{fail}", Counter, memory(|memory| Some(memory.limit_hits)).map(number)),
            ("container.pids.count", "{pid}", UpDownCounter, self.tasks.map(number)),
        ]);
        let faults = [("minor", memory(|memory| memory.minor_faults)), ("major", memory(|memory| memory.major_faults))].into_iter().flat_map(move |(kind, count)| {
            let reading = ("container.paging.faults", "{fault}", Counter, count.map(number));
            observation.points([KeyValue::new(SYSTEM_PAGING_FAULT_TYPE, kind)], [reading])
        });
        let modes = [("user", self.cpu.usage_in_usermode, self.cores.and_then(|cores| cores.user)), ("system", self.cpu.usage_in_kernelmode, self.cores.and_then(|cores| cores.system))];
        let since = self.cores.map_or_default(|cores| unix_nanos(cores.since));
        let cpu = modes.into_iter().flat_map(move |(mode, spent, cores)| {
            let mode = [KeyValue::new(CPU_MODE, mode)];
            let window = observation.points(mode.clone(), [(CONTAINER_CPU_USAGE, "{cpu}", Gauge, cores.map(Value::AsDouble))]);
            let window = window.map(move |(series, point)| (series, NumberDataPoint { start_time_unix_nano: since, ..point }));
            observation.points(mode, [(CONTAINER_CPU_TIME, "s", Counter, seconds(spent))]).chain(window)
        });
        let networks = self.networks.iter().flatten().flat_map(move |(interface, io)| {
            let directions = [("receive", io.rx_bytes, io.rx_packets, io.rx_dropped), ("transmit", io.tx_bytes, io.tx_packets, io.tx_dropped)];
            directions.into_iter().flat_map(move |(direction, bytes, packets, dropped)| {
                observation.points([KeyValue::new(NETWORK_INTERFACE_NAME, interface.clone()), KeyValue::new(NETWORK_IO_DIRECTION, direction)], [
                    (CONTAINER_NETWORK_IO, "By", Counter, bytes.map(number)),
                    ("container.network.packet.count", "{packet}", Counter, packets.map(number)),
                    ("container.network.packet.dropped", "{packet}", Counter, dropped.map(number)),
                ])
            })
        });
        let transfers = self.disk_bytes.iter().flatten().flat_map(move |row| {
            let direction = device_number(row).zip(row.op.clone());
            let attributes = direction.map(|(device, operation)| [KeyValue::new("system.device.number", device), KeyValue::new(DISK_IO_DIRECTION, operation)]);
            attributes.into_iter().flat_map(move |attributes| observation.points(attributes, [(CONTAINER_DISK_IO, "By", Counter, row.value.map(number))]))
        });
        whole.chain(faults).chain(cpu).chain(networks).chain(transfers)
    }
}
