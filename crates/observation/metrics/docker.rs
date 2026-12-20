use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;

use bollard::Docker;
use bollard::models::{ContainerBlkioStatEntry, ContainerNetworkStats, ContainerStatsResponse, ContainerSummaryStateEnum};
use bollard::query_parameters::StatsOptions;
use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE};
use opentelemetry_semantic_conventions::metric::{CONTAINER_CPU_TIME, CONTAINER_DISK_IO, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET, CONTAINER_NETWORK_IO};
use serde::{Serialize, Serializer};

use crate::error::{MetricsError, diagnostic};
use crate::measurements::{Series, number};
use crate::otlp::unix_nanos;

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Observation {
    Sampled {
        metrics: Box<Measurements>,
    },
    Unavailable {
        state: ContainerSummaryStateEnum,
    },
    Failed {
        #[serde(serialize_with = "diagnostic")]
        error: Box<MetricsError>,
    },
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Measurements {
    pub time: Timestamp,
    pub started: Option<Timestamp>,
    pub cpu: Cpu,
    pub memory: Memory,
    pub networks: Option<BTreeMap<String, NetworkIo>>,
    pub block_io: BlockIo,
    pub tasks: Option<u64>,
    pub task_limit: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Cpu {
    pub total_ns: Option<u64>,
    pub user_ns: Option<u64>,
    pub system_ns: Option<u64>,
    pub periods: Option<u64>,
    pub throttled_periods: Option<u64>,
    pub throttled_ns: Option<u64>,
    pub engine_online_cpus: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Memory {
    pub usage_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    pub limit_hits: Option<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NetworkIo {
    pub receive: Traffic,
    pub transmit: Traffic,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Traffic {
    pub bytes: Option<u64>,
    pub packets: Option<u64>,
    pub errors: Option<u64>,
    pub dropped: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BlockIo {
    pub bytes: Option<BTreeMap<Device, DeviceIo>>,
    pub operations: Option<BTreeMap<Device, DeviceIo>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Device {
    pub major: u64,
    pub minor: u64,
}

impl fmt::Display for Device {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}:{}", self.major, self.minor) }
}

impl Serialize for Device {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DeviceIo {
    pub read: Option<u64>,
    pub write: Option<u64>,
}

pub async fn observe(docker: &Docker, id: &str, state: Option<ContainerSummaryStateEnum>, network_mode: Option<&str>) -> (Observation, Option<MetricsError>) {
    match state {
        Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::PAUSED) => (),
        Some(state) => return (Observation::Unavailable { state }, None),
        None => return (Observation::Failed { error: Box::new(MetricsError::NoState) }, None),
    }
    let options = StatsOptions { stream: false, one_shot: true };
    let stream = docker.stats(id, Some(options));
    let sample = core::pin::pin!(stream).try_next().await;
    let metadata = docker.inspect_container(id, None).await;
    let network = metadata.as_ref().ok().and_then(|seen| seen.host_config.as_ref()?.network_mode.as_deref());
    let shared = network_mode.is_some_and(shared_network) || network.is_some_and(shared_network);
    let network_known = network.is_some() || network_mode.is_some();
    let start = metadata.map_err(MetricsError::from).and_then(|seen| seen.state.and_then(|state| state.started_at).map(|started| started.parse()).transpose().map_err(MetricsError::from));
    let sample = sample.map_err(MetricsError::from).and_then(|sample| Measurements::try_from(sample.ok_or(MetricsError::NoSample)?));
    let status = match sample {
        Ok(metrics) => Observation::Sampled {
            metrics: Box::new(Measurements {
                started: start.as_ref().ok().copied().flatten().filter(|at| *at > Timestamp::UNIX_EPOCH && *at < metrics.time),
                networks: metrics.networks.filter(|_| !shared && network_known),
                ..metrics
            }),
        },
        Err(error) => Observation::Failed { error: Box::new(error) },
    };
    (status, start.err())
}

fn shared_network(mode: &str) -> bool { mode == "host" || mode.starts_with("container:") }

impl TryFrom<ContainerStatsResponse> for Measurements {
    type Error = MetricsError;

    fn try_from(sample: ContainerStatsResponse) -> Result<Self, Self::Error> {
        match sample.os_type.as_deref() {
            Some("linux") | None => Ok(()),
            Some(platform) => Err(MetricsError::Platform(platform.to_owned())),
        }?;
        let time: Timestamp = sample.read.as_deref().ok_or(MetricsError::NoSample)?.parse()?;
        (time > Timestamp::UNIX_EPOCH).then_some(()).ok_or(MetricsError::NoSample)?;
        let tasks = sample.pids_stats.unwrap_or_default();
        Ok(Self {
            time,
            started: None,
            cpu: sample.cpu_stats.map_or_else(Cpu::default, |stats| {
                let usage = stats.cpu_usage.unwrap_or_default();
                let limit = stats.throttling_data.unwrap_or_default();
                Cpu {
                    total_ns: usage.total_usage,
                    user_ns: usage.usage_in_usermode,
                    system_ns: usage.usage_in_kernelmode,
                    periods: limit.periods,
                    throttled_periods: limit.throttled_periods,
                    throttled_ns: limit.throttled_time,
                    engine_online_cpus: stats.online_cpus,
                }
            }),
            memory: sample.memory_stats.map_or_else(Memory::default, |stats| {
                let inactive = stats.stats.as_ref().and_then(|raw| raw.get("total_inactive_file").or_else(|| raw.get("inactive_file")));
                Memory {
                    usage_bytes: stats.usage,
                    working_set_bytes: stats.usage.zip(inactive).and_then(|(usage, inactive)| usage.checked_sub(*inactive)),
                    limit_bytes: stats.limit,
                    limit_hits: stats.failcnt,
                }
            }),
            networks: sample.networks.map(|interfaces| interfaces.into_iter().map(|(name, counters)| (name, counters.into())).collect()),
            block_io: sample
                .blkio_stats
                .map_or_else(BlockIo::default, |stats| BlockIo { bytes: stats.io_service_bytes_recursive.map(by_device), operations: stats.io_serviced_recursive.map(by_device) }),
            tasks: tasks.current,
            task_limit: tasks.limit,
        })
    }
}

impl From<ContainerNetworkStats> for NetworkIo {
    fn from(stats: ContainerNetworkStats) -> Self {
        Self {
            receive: Traffic { bytes: stats.rx_bytes, packets: stats.rx_packets, errors: stats.rx_errors, dropped: stats.rx_dropped },
            transmit: Traffic { bytes: stats.tx_bytes, packets: stats.tx_packets, errors: stats.tx_errors, dropped: stats.tx_dropped },
        }
    }
}

fn by_device(entries: Vec<ContainerBlkioStatEntry>) -> BTreeMap<Device, DeviceIo> {
    entries.into_iter().filter_map(|entry| Some((Device { major: entry.major?, minor: entry.minor? }, entry.op?, entry.value?))).fold(
        BTreeMap::<Device, DeviceIo>::new(),
        |mut devices, (device, op, value)| {
            match op.as_str() {
                reading if reading.eq_ignore_ascii_case("read") => devices.entry(device).or_default().read = Some(value),
                reading if reading.eq_ignore_ascii_case("write") => devices.entry(device).or_default().write = Some(value),
                _ => (),
            }
            devices
        },
    )
}

// --- [PRESENTATION] --------------------------------------------------------------------

impl fmt::Display for Measurements {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seconds = |reading: Option<u64>| reading.map(|ns| Duration::from_nanos(ns).as_secs_f64());
        writeln!(formatter, "  Sample {}", self.time)?;
        if let Some(started) = self.started {
            writeln!(formatter, "  Container started {started}")?;
        }
        writeln!(formatter, "  CPU {} (user {}, system {})", quantity(seconds(self.cpu.total_ns), "s"), quantity(seconds(self.cpu.user_ns), "s"), quantity(seconds(self.cpu.system_ns), "s"))?;
        if let Some(cpus) = self.cpu.engine_online_cpus {
            writeln!(formatter, "  Docker engine · {cpus} online CPUs")?;
        }
        if let Some(throttled) = self.cpu.throttled_periods {
            writeln!(formatter, "  CPU throttled {throttled}/{} for {}", quantity(self.cpu.periods, " periods"), quantity(seconds(self.cpu.throttled_ns), "s"))?;
        }
        if let Some(hits) = self.memory.limit_hits {
            writeln!(formatter, "  Memory limit reached {hits} times")?;
        }
        writeln!(formatter, "  Memory {} (working set {}, limit {})", quantity(self.memory.usage_bytes, "B"), quantity(self.memory.working_set_bytes, "B"), quantity(self.memory.limit_bytes, "B"))?;
        if let Some(tasks) = self.tasks {
            match self.task_limit {
                Some(0) => writeln!(formatter, "  Tasks {tasks} (unlimited)"),
                limit => writeln!(formatter, "  Tasks {tasks} (limit {})", quantity(limit, "tasks")),
            }?;
        }
        match &self.networks {
            Some(networks) if networks.is_empty() => writeln!(formatter, "  Network has no interfaces"),
            Some(networks) => networks
                .iter()
                .try_for_each(|(interface, io)| writeln!(formatter, "  Network {interface} received {}, transmitted {}", quantity(io.receive.bytes, "B"), quantity(io.transmit.bytes, "B"))),
            None => writeln!(formatter, "  Network unavailable"),
        }?;
        [("Block I/O", "B", &self.block_io.bytes), ("Block operations", "operations", &self.block_io.operations)].into_iter().try_for_each(|(metric, unit, devices)| match devices {
            Some(devices) if devices.is_empty() => writeln!(formatter, "  {metric} has no devices"),
            Some(devices) => devices.iter().try_for_each(|(device, io)| writeln!(formatter, "  {metric} {device} read {}, wrote {}", quantity(io.read, unit), quantity(io.write, unit))),
            None => writeln!(formatter, "  {metric} unavailable"),
        })
    }
}

fn quantity<T>(value: Option<T>, unit: &str) -> impl fmt::Display
where T: fmt::Display {
    fmt::from_fn(move |formatter| match &value {
        Some(value) => write!(formatter, "{value} {unit}"),
        None => formatter.write_str("unavailable"),
    })
}

impl Measurements {
    pub fn metrics(&self) -> Vec<Metric> {
        let Some(time) = unix_nanos(self.time) else { return Vec::new() };
        let series = |name, unit| Series { time, start: 0, name, unit };
        let cgroup = |name, unit| series(name, unit).since(self.started);
        let cpu = cgroup(CONTAINER_CPU_TIME, "s");
        let cpu_time = |nanos| Value::AsDouble(Duration::from_nanos(nanos).as_secs_f64());
        let cpu_points = match (self.cpu.user_ns, self.cpu.system_ns) {
            (None, None) => self.cpu.total_ns.map(|nanos| cpu.point(cpu_time(nanos), [])).into_iter().collect(),
            (user, system) => [("user", user), ("system", system)].into_iter().filter_map(|(mode, nanos)| Some(cpu.point(cpu_time(nanos?), [KeyValue::new(CPU_MODE, mode)]))).collect(),
        };
        let memory = |name, value: Option<u64>, kind| {
            let memory = match kind {
                Some(_) => cgroup(name, "By"),
                None => series(name, "By"),
            };
            value.and_then(|bytes| memory.reading(number(bytes), kind))
        };
        let network = |name, unit, count: fn(&Traffic) -> Option<u64>| {
            let readings = self.networks.iter().flatten().map(|(interface, io)| (interface.clone(), [("receive", count(&io.receive)), ("transmit", count(&io.transmit))]));
            series(name, unit).directions(NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, readings)
        };
        let disk = |name, unit, devices: &Option<BTreeMap<Device, DeviceIo>>| {
            let readings = devices.iter().flatten().map(|(device, io)| (device.to_string(), [("read", io.read), ("write", io.write)]));
            cgroup(name, unit).directions(SYSTEM_DEVICE, DISK_IO_DIRECTION, readings)
        };
        let counter = |name, unit, value: Option<u64>| value.and_then(|value| cgroup(name, unit).reading(number(value), Some(true)));
        let gauge = |name, unit, value: Option<u64>| value.and_then(|value| series(name, unit).reading(number(value), None));
        [
            cpu.metric(cpu_points, Some(true)),
            self.cpu.total_ns.and_then(|value| cgroup("zirbana.container.cpu.total_time", "s").reading(cpu_time(value), Some(true))),
            counter("zirbana.container.cpu.periods", "{period}", self.cpu.periods),
            self.cpu.throttled_ns.and_then(|value| cgroup("zirbana.container.cpu.throttled", "s").reading(cpu_time(value), Some(true))),
            counter("zirbana.container.cpu.throttled_periods", "{period}", self.cpu.throttled_periods),
            counter("zirbana.container.memory.limit_hits", "{event}", self.memory.limit_hits),
            memory(CONTAINER_MEMORY_USAGE, self.memory.usage_bytes, Some(false)),
            memory(CONTAINER_MEMORY_WORKING_SET, self.memory.working_set_bytes, Some(false)),
            memory("zirbana.container.memory.limit", self.memory.limit_bytes, None),
            network(CONTAINER_NETWORK_IO, "By", |traffic| traffic.bytes),
            network("zirbana.container.network.packets", "{packet}", |traffic| traffic.packets),
            network("zirbana.container.network.errors", "{error}", |traffic| traffic.errors),
            network("zirbana.container.network.dropped", "{packet}", |traffic| traffic.dropped),
            disk(CONTAINER_DISK_IO, "By", &self.block_io.bytes),
            disk("zirbana.container.disk.operations", "{operation}", &self.block_io.operations),
            gauge("zirbana.container.tasks", "{task}", self.tasks),
            gauge("zirbana.container.tasks.limit", "{task}", self.task_limit.filter(|limit| *limit != 0)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}
