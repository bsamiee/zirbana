use core::time::Duration;

use bollard::models::ContainerThrottlingData;
use itertools::chain;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_PAGING_FAULT_TYPE};
use opentelemetry_semantic_conventions::metric::{
    CONTAINER_CPU_TIME, CONTAINER_CPU_USAGE, CONTAINER_DISK_IO, CONTAINER_MEMORY_AVAILABLE, CONTAINER_MEMORY_RSS, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET, CONTAINER_NETWORK_IO,
    CONTAINER_UPTIME,
};
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Measurement, metrics, states, with_attributes};

use super::{ContainerState, ContainerUsage, Measurements, Memory, device_number};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ContainerUsage {
    pub fn metrics(&self) -> Vec<Metric> {
        let container = self.container.0.as_ref().ok();
        chain!(container.map(ContainerState::metrics), self.sample.0.iter().flatten().map(|sample| sample.metrics(container))).flatten().collect()
    }
}

impl ContainerState {
    fn metrics(&self) -> Vec<Metric> {
        let limits = [
            Counter.integer("container.restarts", "{restart}", self.restarts),
            Gauge.double("container.cpu.limit", "{cpu}", self.cpu_limit),
            UpDownCounter.integer("container.memory.usage.limit", "By", self.memory_limit_bytes),
            UpDownCounter.integer("container.pids.limit", "{pid}", self.task_limit),
        ];
        let lifecycle =
            states("container.state.status", "{container}", "container.state.status", &["created", "running", "paused", "restarting", "removing", "exited", "dead"], [self.status.as_ref()]);
        let health =
            self.health.iter().flat_map(|health| states("container.state.health.status", "{container}", "container.state.health.state", &["starting", "healthy", "unhealthy"], [health.as_ref()]));
        metrics(self.time, None, chain!(limits, lifecycle, health))
    }
}

impl Measurements {
    #[expect(clippy::literal_string_with_formatting_args, reason = "The braces are part of a unit")]
    fn metrics(&self, container: Option<&ContainerState>) -> Vec<Metric> {
        let started = container.and_then(|held| held.started).filter(|at| *at < self.time);
        let seconds = |nanos: Option<u64>| nanos.map(|nanos| Duration::from_nanos(nanos).as_secs_f64());
        let throttling = |count: fn(&ContainerThrottlingData) -> Option<u64>| self.throttling.as_ref().and_then(count);
        let memory = |count: fn(&Memory) -> Option<u64>| self.memory.as_ref().and_then(count);
        let working_set = memory(|memory| memory.working_set_bytes);
        let available = container.and_then(|held| held.memory_limit_bytes).zip(working_set).map(|(limit, used)| limit.saturating_sub(used));
        let whole = [
            Gauge.double(CONTAINER_UPTIME, "s", started.map(|at| self.time.duration_since(at).as_secs_f64())),
            Gauge.integer("container.cpu.logical.count", "{cpu}", self.online_cpus.map(u64::from)),
            Counter.integer("container.cpu.throttling_data.periods", "{period}", throttling(|data| data.periods)),
            Counter.integer("container.cpu.throttling_data.throttled_periods", "{period}", throttling(|data| data.throttled_periods)),
            Counter.integer("container.cpu.throttling_data.throttled_time", "ns", throttling(|data| data.throttled_time)),
            UpDownCounter.integer(CONTAINER_MEMORY_USAGE, "By", memory(|memory| Some(memory.used_bytes))),
            UpDownCounter.integer(CONTAINER_MEMORY_WORKING_SET, "By", working_set),
            UpDownCounter.integer(CONTAINER_MEMORY_RSS, "By", memory(|memory| memory.anonymous_bytes)),
            UpDownCounter.integer(CONTAINER_MEMORY_AVAILABLE, "By", available),
            Counter.integer("container.memory.fails", "{fail}", memory(|memory| Some(memory.limit_hits))),
            UpDownCounter.integer("container.pids.count", "{pid}", self.tasks),
        ];
        let faults = [("minor", memory(|memory| memory.minor_faults)), ("major", memory(|memory| memory.major_faults))]
            .into_iter()
            .flat_map(|(kind, count)| with_attributes([(SYSTEM_PAGING_FAULT_TYPE, kind)], [Counter.integer("container.paging.faults", "{fault}", count)]));
        let modes = [("user", self.cpu.usage_in_usermode, self.cores.and_then(|cores| cores.user)), ("system", self.cpu.usage_in_kernelmode, self.cores.and_then(|cores| cores.system))];
        let cpu = modes.into_iter().flat_map(|(mode, spent, cores)| {
            let window = Gauge.double(CONTAINER_CPU_USAGE, "{cpu}", cores).map(|cores| Measurement { start: self.cores.map(|cores| cores.since), ..cores });
            with_attributes([(CPU_MODE, mode)], [Counter.double(CONTAINER_CPU_TIME, "s", seconds(spent)), window])
        });
        let networks = self.networks.iter().flatten().flat_map(|(interface, io)| {
            let directions = [("receive", io.rx_bytes, io.rx_packets, io.rx_dropped), ("transmit", io.tx_bytes, io.tx_packets, io.tx_dropped)];
            directions.into_iter().flat_map(move |(direction, bytes, packets, dropped)| {
                with_attributes([(NETWORK_INTERFACE_NAME, interface.as_str()), (NETWORK_IO_DIRECTION, direction)], [
                    Counter.integer(CONTAINER_NETWORK_IO, "By", bytes),
                    Counter.integer("container.network.packet.count", "{packet}", packets),
                    Counter.integer("container.network.packet.dropped", "{packet}", dropped),
                ])
            })
        });
        let transfers = self.disk_bytes.iter().flatten().filter_map(|row| {
            let attributes = [("system.device.number", device_number(row)?), (DISK_IO_DIRECTION, row.op.clone()?)];
            Some(with_attributes(attributes, [Counter.integer(CONTAINER_DISK_IO, "By", row.value)]))
        });
        metrics(self.time, started, chain!(whole, faults, cpu, networks, transfers.flatten()))
    }
}
