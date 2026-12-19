use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::thread::available_parallelism;

use bollard::query_parameters::StatsOptions;
use bollard_stubs::models::{ContainerBlkioStatEntry, ContainerNetworkStats, ContainerStatsResponse, ContainerSummary, ContainerSummaryStateEnum};
use futures::future::{self, OptionFuture};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::Serialize;
use zirbana_docker::{Docker, Label, Project, labelled};
use zirbana_document::Member;

use crate::{ContainerObservation, MetricsError, Observation, Postgres, SampleFailure, Snapshot};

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
    pub bytes: Option<BTreeMap<String, DeviceIo>>,
    pub operations: Option<BTreeMap<String, DeviceIo>>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DeviceIo {
    pub read: Option<u64>,
    pub write: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(docker: &Docker, project: &Project) -> Result<Snapshot, MetricsError> {
    let project_name = project.to_string();
    let held = docker.project_containers(project).await.map_err(|source| MetricsError::List { project: project_name.clone(), source })?;
    let capacity = available_parallelism().map_or(1, core::num::NonZero::get);
    let (containers, mut failures) = stream::iter(held)
        .map(|container| read(docker, container))
        .buffer_unordered(capacity)
        .fold((BTreeMap::new(), Vec::new()), async |(mut containers, mut failures), outcome| {
            match outcome {
                Ok((id, observation, independent)) => {
                    failures.extend(independent.into_iter().flatten());
                    containers.insert(id, observation);
                }
                Err(error) => failures.push(error),
            }
            (containers, failures)
        })
        .await;
    failures.sort_unstable();
    Ok(Snapshot { project: project_name, containers, failures })
}

async fn read(docker: &Docker, container: ContainerSummary) -> Result<(String, ContainerObservation, [Option<SampleFailure>; 2]), SampleFailure> {
    let name = container.names.and_then(|names| names.into_iter().next()).map(|name| name.trim_start_matches('/').to_owned());
    let id = container.id.ok_or_else(|| SampleFailure::ContainerId { name: name.clone().unwrap_or_else(|| "an unnamed container".to_owned()) })?;
    let database = container.state == Some(ContainerSummaryStateEnum::RUNNING) && labelled(container.labels.as_ref(), Label::Member) == Some(Member::Postgres.into());
    let server = OptionFuture::from(database.then(|| Postgres::observe(docker, &id)));
    let sample = async {
        match container.state {
            Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::PAUSED) => {
                let network_mode = container.host_config.and_then(|config| config.network_mode);
                let shared_network = network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
                let options = StatsOptions { stream: false, one_shot: true };
                let stream = docker.stats(&id, Some(options));
                let outcome = core::pin::pin!(stream)
                    .try_next()
                    .await
                    .map_err(|source| source.to_string())
                    .and_then(|sample| sample.ok_or_else(|| "Docker closed the statistics stream without a sample".to_owned()))
                    .and_then(|sample| {
                        let networks = if shared_network { None } else { sample.networks };
                        Measurements::try_from(ContainerStatsResponse { networks, ..sample }).map_err(|source| source.to_string())
                    });
                match outcome {
                    Ok(mut metrics) => {
                        let started = docker
                            .inspect_container(&id, None)
                            .await
                            .map_err(|error| error.to_string())
                            .and_then(|inspected| inspected.state.and_then(|state| state.started_at).map(|started| started.parse::<Timestamp>()).transpose().map_err(|error| error.to_string()));
                        let failure = match started {
                            Ok(start) => {
                                metrics.started = start.filter(|start| *start > Timestamp::UNIX_EPOCH && *start < metrics.time);
                                None
                            }
                            Err(error) => Some(SampleFailure::ContainerStart { container: id.clone(), error }),
                        };
                        (Observation::Sampled { metrics: Box::new(metrics) }, failure)
                    }
                    Err(error) => (Observation::Failed { error }, None),
                }
            }
            Some(state) => (Observation::Unavailable { state }, None),
            None => (Observation::Failed { error: "Docker omitted the container state".to_owned() }, None),
        }
    };
    let ((status, metadata), server) = future::join(sample, server).await;
    let (postgres, postgres_error) = match server.transpose() {
        Ok(observed) => (observed.map(Box::new), None),
        Err(error) => (None, Some(SampleFailure::Postgres { container: id.clone(), error })),
    };
    Ok((id, ContainerObservation { name, postgres, status }, [metadata, postgres_error]))
}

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

fn by_device(entries: Vec<ContainerBlkioStatEntry>) -> BTreeMap<String, DeviceIo> {
    entries.into_iter().filter_map(|entry| Some(((entry.major?, entry.minor?), entry.op?, entry.value?))).fold(BTreeMap::<String, DeviceIo>::new(), |mut devices, ((major, minor), op, value)| {
        match op.as_str() {
            "Read" | "read" => devices.entry(format!("{major}:{minor}")).or_default().read = Some(value),
            "Write" | "write" => devices.entry(format!("{major}:{minor}")).or_default().write = Some(value),
            _ => (),
        }
        devices
    })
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
