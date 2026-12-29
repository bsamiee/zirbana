use core::{fmt, time::Duration};
use std::{collections::BTreeMap, error::Report};

use bollard::models::{
    ContainerBlkioStatEntry, ContainerCpuUsage, ContainerInspectResponse, ContainerMemoryStats, ContainerNetworkStats, ContainerStateStatusEnum, ContainerStatsResponse, ContainerThrottlingData,
    HealthStatusEnum, HostConfig,
};
use bollard::{errors::Error, query_parameters::StatsOptions};
use bytesize::ByteSize;
use futures::{Stream, TryFutureExt, TryStreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use tokio::time::{Instant, sleep, sleep_until};
use zirbana_machine::facts;

use crate::client::{Docker, within};
use crate::containers::instant;
use crate::errors::{DockerError, allow_missing};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "opentelemetry")]
mod metrics;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, JsonSchema)]
pub struct ContainerUsage {
    #[serde(serialize_with = "facts::outcome")]
    #[schemars(with = "facts::Reading<ContainerState>")]
    pub container: Result<ContainerState, DockerError>,
    #[serde(serialize_with = "facts::outcome")]
    #[schemars(with = "facts::Reading<Option<Measurements>>")]
    pub sample: Result<Option<Measurements>, DockerError>,
}

impl fmt::Display for ContainerUsage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.container {
            Ok(container) => write!(out, "{container}"),
            Err(error) => writeln!(out, "  Container inspection failed: {}", Report::new(error)),
        }?;
        match &self.sample {
            Ok(sample) => sample.iter().try_for_each(|sample| write!(out, "{sample}")),
            Err(error) => writeln!(out, "  Container sample failed: {}", Report::new(error)),
        }
    }
}

// --- [STATE]

#[derive(Debug, Clone, Serialize, PartialEq, JsonSchema)]
pub struct ContainerState {
    #[schemars(with = "String")]
    pub time: Timestamp,
    #[schemars(with = "String")]
    pub status: ContainerStateStatusEnum,
    #[schemars(with = "Option<String>")]
    pub started: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub finished: Option<Timestamp>,
    pub exit_code: Option<i64>,
    pub oom_killed: Option<bool>,
    pub start_error: Option<String>,
    pub restarts: Option<i64>,
    #[schemars(with = "Option<String>")]
    pub health: Option<HealthStatusEnum>,
    pub failing_streak: Option<i64>,
    pub cpu_limit: Option<f64>,
    pub memory_limit_bytes: Option<u64>,
    pub task_limit: Option<u64>,
    pub network_mode: Option<String>,
}

impl ContainerState {
    pub fn new(inspection: ContainerInspectResponse, received: Timestamp) -> Result<Self, DockerError> {
        let state = inspection.state.unwrap_or_default();
        let health = state.health.unwrap_or_default();
        let host = inspection.host_config.unwrap_or_default();
        let started = instant("start time of a container", state.started_at.as_deref())?;
        let finished = instant("end time of a container", state.finished_at.as_deref())?.filter(|at| Some(*at) >= started);
        Ok(Self {
            time: received,
            status: state.status.ok_or_else(|| DockerError::missing("state of a container"))?,
            started,
            finished,
            exit_code: state.exit_code.filter(|code| finished.is_some() || *code != 0),
            oom_killed: state.oom_killed,
            start_error: state.error.filter(|error| !error.is_empty()),
            restarts: inspection.restart_count,
            health: health.status,
            failing_streak: health.failing_streak,
            cpu_limit: cpu_limit(&host),
            memory_limit_bytes: limit(host.memory),
            task_limit: limit(host.pids_limit),
            network_mode: host.network_mode,
        })
    }
}

impl fmt::Display for ContainerState {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = self.status;
        let facts = [
            Some(self.finished.or(self.started).map_or_else(|| status.to_string(), |since| format!("{status} since {since}"))),
            self.exit_code.map(|code| format!("exit code {code}")),
            self.oom_killed.filter(|killed| *killed).map(|_| "out of memory kill".to_owned()),
            self.start_error.as_ref().map(|error| format!("start failed: {error}")),
            self.health.map(|health| health.to_string()),
            self.failing_streak.map(|count| format!("failed checks {count}")),
            self.restarts.map(|count| format!("restarts {count}")),
            self.network_mode.as_ref().map(|mode| format!("network {mode}")),
            self.cpu_limit.map(|cpus| format!("limit {cpus} CPUs")),
            self.memory_limit_bytes.map(|bytes| format!("limit {}", ByteSize(bytes))),
            self.task_limit.map(|tasks| format!("limit {tasks} tasks")),
        ];
        line(out, "Container", facts)
    }
}

// --- [MEASUREMENTS]

#[derive(Debug, Clone, Serialize, PartialEq, JsonSchema)]
pub struct Measurements {
    #[schemars(with = "String")]
    pub time: Timestamp,
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    pub cpu: ContainerCpuUsage,
    pub cores: Option<Cores>,
    pub online_cpus: Option<u32>,
    #[schemars(with = "Option<BTreeMap<String, Option<u64>>>")]
    pub throttling: Option<ContainerThrottlingData>,
    pub memory_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub rss_bytes: Option<u64>,
    pub memory_limit_hits: Option<u64>,
    pub minor_faults: Option<u64>,
    pub major_faults: Option<u64>,
    pub tasks: Option<u64>,
    #[schemars(with = "Option<BTreeMap<String, BTreeMap<String, Option<u64>>>>")]
    pub networks: Option<BTreeMap<String, ContainerNetworkStats>>,
    #[schemars(with = "Option<Vec<BTreeMap<String, serde_json::Value>>>")]
    pub disk_bytes: Option<Vec<ContainerBlkioStatEntry>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub working_set: Option<u64>,
    pub limit: Option<u64>,
}

impl From<&ContainerMemoryStats> for Memory {
    fn from(memory: &ContainerMemoryStats) -> Self {
        let working_set = memory.usage.zip(counted(memory, "inactive_file")).map(|(usage, inactive)| usage.saturating_sub(inactive));
        Self { working_set, limit: memory.limit }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, JsonSchema)]
pub struct Cores {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub total: f64,
    pub user: Option<f64>,
    pub system: Option<f64>,
}

impl Measurements {
    pub fn new(frame: ContainerStatsResponse, container: Option<&ContainerState>, previous: Option<&Self>) -> Result<Option<Self>, DockerError> {
        let read = instant("time of a container sample", frame.read.as_deref())?;
        Ok(read.map(|time| {
            let processor = frame.cpu_stats.unwrap_or_default();
            let cpu = processor.cpu_usage.filter(|spent| spent.total_usage > Some(0)).unwrap_or_default();
            let started = container.and_then(|held| held.started);
            let memory = frame.memory_stats.filter(|memory| memory.usage.is_some()).unwrap_or_default();
            let count = |name| counted(&memory, name);
            let major_faults = count("pgmajfault");
            let owns_network = container.and_then(|held| held.network_mode.as_deref()).is_some_and(|mode| !mode.starts_with("container:"));
            let cores = started.zip(previous).and_then(|(started, earlier)| Cores::between(started, earlier, time, &cpu));
            Self {
                time,
                cpu,
                cores,
                online_cpus: processor.online_cpus,
                throttling: processor.throttling_data.filter(|data| data.periods > Some(0)),
                memory_bytes: memory.usage,
                working_set_bytes: Memory::from(&memory).working_set,
                rss_bytes: count("anon").or_else(|| count("rss")),
                memory_limit_hits: memory.usage.map(|_| memory.failcnt.unwrap_or_default()),
                minor_faults: count("pgfault").zip(major_faults).and_then(|(faults, major)| faults.checked_sub(major)),
                major_faults,
                tasks: frame.pids_stats.and_then(|counts| counts.current),
                networks: frame.networks.filter(|_| owns_network).map(|networks| networks.into_iter().map(|(name, io)| (name, network_byte_counts(io))).collect()),
                disk_bytes: frame.blkio_stats.and_then(|disks| disks.io_service_bytes_recursive).map(|rows| rows.into_iter().filter_map(block_io_transfer).collect()),
            }
        }))
    }
}

impl Cores {
    fn between(started: Timestamp, earlier: &Measurements, time: Timestamp, spent: &ContainerCpuUsage) -> Option<Self> {
        let since = earlier.time;
        let window = Duration::try_from(time.duration_since(since)).ok().filter(|window| started <= since && !window.is_zero())?;
        let used = |now: Option<u64>, before: Option<u64>| Some(Duration::from_nanos(now?.checked_sub(before?)?).div_duration_f64(window));
        Some(Self {
            since,
            total: used(spent.total_usage, earlier.cpu.total_usage)?,
            user: used(spent.usage_in_usermode, earlier.cpu.usage_in_usermode),
            system: used(spent.usage_in_kernelmode, earlier.cpu.usage_in_kernelmode),
        })
    }
}

impl fmt::Display for Measurements {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let spent = |mode: &str, nanos: Option<u64>| nanos.map(|nanos| format!("{mode} {:.1?}", Duration::from_nanos(nanos)));
        let size = |subject: &str, bytes: Option<u64>| bytes.map(|bytes| format!("{subject} {}", ByteSize(bytes)));
        let throttled = |data: &ContainerThrottlingData| Some(format!("throttled {} of {} periods for {:.1?}", data.throttled_periods?, data.periods?, Duration::from_nanos(data.throttled_time?)));
        let processor = [
            self.cores.map(|cores| format!("{:.2} cores", cores.total)),
            spent("user", self.cpu.usage_in_usermode),
            spent("system", self.cpu.usage_in_kernelmode),
            self.online_cpus.map(|count| format!("online CPUs {count}")),
            self.throttling.as_ref().and_then(throttled),
        ];
        let memory =
            [size("used", self.memory_bytes), size("working set", self.working_set_bytes), size("anonymous", self.rss_bytes), self.memory_limit_hits.map(|count| format!("limit hits {count}"))];
        line(out, "Sample", [Some(self.time.to_string()), self.tasks.map(|count| format!("tasks {count}"))])?;
        line(out, "CPU", processor)?;
        line(out, "Memory", memory)?;
        self.networks.iter().flatten().try_for_each(|(name, io)| line(out, "Network", [Some(name.clone()), size("received", io.rx_bytes), size("transmitted", io.tx_bytes)]))?;
        self.disk_bytes.iter().flatten().try_for_each(|row| line(out, "Disk", [device_number(row), size(row.op.as_deref().unwrap_or_default(), row.value)]))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SAMPLING]

impl Docker {
    pub fn usage(&self, id: &str, every: Duration) -> impl Stream<Item = ContainerUsage> { stream::unfold((Instant::now(), None), move |(due, previous)| self.sampled(id, every, due, previous)) }

    async fn sampled(&self, id: &str, every: Duration, due: Instant, previous: Option<Measurements>) -> Option<(ContainerUsage, (Instant, Option<Measurements>))> {
        sleep_until(due).await;
        let next = Instant::now() + every;
        let usage = self.statistics(id, previous.as_ref(), next).await;
        let latest = usage.sample.as_ref().ok().and_then(Option::as_ref).cloned().or(previous);
        Some((usage, (next, latest)))
    }

    pub async fn statistics(&self, id: &str, previous: Option<&Measurements>, deadline: Instant) -> ContainerUsage {
        const WINDOW: Duration = Duration::from_secs(1);
        let inspecting = within(deadline.saturating_duration_since(Instant::now()), id, self.api().inspect_container(id, None));
        let (container, sampled) = future::join(inspecting.and_then(async |inspection| ContainerState::new(inspection, Timestamp::now())), self.frame(id, deadline)).await;
        let held = container.as_ref().ok();
        let sample = match (sampled.and_then(|frame| Measurements::new(frame, held, previous)), previous) {
            (Ok(Some(first)), None) if held.is_some() && Instant::now() + WINDOW < deadline => {
                sleep(WINDOW).await;
                let second = self.frame(id, deadline).await.and_then(|frame| Measurements::new(frame, held, Some(&first)));
                Ok(second.ok().flatten().or(Some(first)))
            }
            (sample, _) => sample,
        };
        ContainerUsage { container, sample }
    }

    pub async fn memory(&self, id: &str) -> Result<Option<Memory>, DockerError> {
        let frame = allow_missing(self.sample(id).await)?.flatten();
        Ok(frame.and_then(|frame| frame.memory_stats).as_ref().map(Memory::from))
    }

    async fn frame(&self, id: &str, deadline: Instant) -> Result<ContainerStatsResponse, DockerError> {
        let frame = within(deadline.saturating_duration_since(Instant::now()), id, self.sample(id)).await?;
        frame.ok_or_else(|| DockerError::missing(format!("statistics of container {id}")))
    }

    async fn sample(&self, id: &str) -> Result<Option<ContainerStatsResponse>, Error> { self.api().stats(id, Some(StatsOptions { stream: false, one_shot: true })).try_next().await }
}

// --- [DECODING]

fn counted(memory: &ContainerMemoryStats, name: &str) -> Option<u64> {
    let counts = memory.stats.as_ref()?;
    counts.get(&format!("total_{name}")).or_else(|| counts.get(name)).copied()
}

fn limit(value: Option<i64>) -> Option<u64> { u64::try_from(value?).ok().filter(|value| *value > 0) }

fn cpu_limit(host: &HostConfig) -> Option<f64> {
    let period = limit(host.cpu_period).map_or(Duration::from_millis(100), Duration::from_micros);
    let pinned = host.cpuset_cpus.iter().flat_map(|set| set.split(',')).filter_map(|range| {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        last.parse::<u32>().ok()?.checked_sub(first.parse().ok()?)?.checked_add(1).map(f64::from)
    });
    let limits = [
        limit(host.nano_cpus).map(|nanos| Duration::from_nanos(nanos).as_secs_f64()),
        limit(host.cpu_quota).map(|quota| Duration::from_micros(quota).div_duration_f64(period)),
        pinned.reduce(|total, count| total + count),
    ];
    limits.into_iter().flatten().min_by(f64::total_cmp)
}

fn network_byte_counts(io: ContainerNetworkStats) -> ContainerNetworkStats { ContainerNetworkStats { rx_errors: None, tx_errors: None, ..io } }

fn block_io_transfer(row: ContainerBlkioStatEntry) -> Option<ContainerBlkioStatEntry> {
    let direction = row.op?.to_ascii_lowercase();
    matches!(direction.as_str(), "read" | "write").then_some(ContainerBlkioStatEntry { op: Some(direction), ..row })
}

fn device_number(row: &ContainerBlkioStatEntry) -> Option<String> { Some(format!("{}:{}", row.major?, row.minor?)) }

fn line(out: &mut fmt::Formatter<'_>, subject: &str, facts: impl IntoIterator<Item = Option<String>>) -> fmt::Result {
    let mut facts = facts.into_iter().flatten().peekable();
    match facts.peek() {
        None => Ok(()),
        Some(_) => writeln!(out, "  {subject} {}", facts.format(" · ")),
    }
}
