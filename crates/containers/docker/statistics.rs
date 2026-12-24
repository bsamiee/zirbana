use core::fmt;
use core::future::ready;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use bollard::models::{
    ContainerBlkioStatEntry, ContainerCpuUsage, ContainerInspectResponse, ContainerNetworkStats, ContainerStateStatusEnum, ContainerStatsResponse, ContainerThrottlingData, HealthStatusEnum,
};
use bollard::query_parameters::StatsOptions;
use futures::future::{self, OptionFuture};
use futures::{Stream, TryFutureExt, TryStreamExt};
use jiff::Timestamp;
use serde::{Serialize, Serializer};
use tokio::time::{Instant, timeout_at};

use crate::client::Docker;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ContainerUsage {
    #[serde(serialize_with = "outcome")]
    pub container: Result<ContainerState, SampleError>,
    #[serde(serialize_with = "outcome")]
    pub sample: Result<Option<Measurements>, SampleError>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ContainerState {
    pub time: Timestamp,
    pub status: ContainerStateStatusEnum,
    pub started: Option<Timestamp>,
    pub finished: Option<Timestamp>,
    pub exit_code: Option<i64>,
    pub oom_killed: Option<bool>,
    pub start_error: Option<String>,
    pub restarts: Option<i64>,
    pub health: Option<HealthStatusEnum>,
    pub failing_streak: Option<i64>,
    pub network_mode: Option<String>,
    pub cpu_limit: Option<f64>,
    pub memory_limit_bytes: Option<u64>,
    pub task_limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Measurements {
    pub time: Timestamp,
    pub cpu_total_ns: Option<u64>,
    pub cpu_user_ns: Option<u64>,
    pub cpu_system_ns: Option<u64>,
    pub cores_since: Option<Timestamp>,
    pub total_cores: Option<f64>,
    pub user_cores: Option<f64>,
    pub system_cores: Option<f64>,
    pub online_cpus: Option<u32>,
    pub throttling: Option<ContainerThrottlingData>,
    pub memory_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub rss_bytes: Option<u64>,
    pub memory_limit_hits: Option<u64>,
    pub minor_faults: Option<u64>,
    pub major_faults: Option<u64>,
    pub tasks: Option<u64>,
    pub networks: Option<BTreeMap<String, ContainerNetworkStats>>,
    pub disk_bytes: Option<Vec<ContainerBlkioStatEntry>>,
}

#[derive(Debug, thiserror::Error)]
pub enum SampleError {
    #[error("Docker returned no current container sample")]
    NoSample,
    #[error("Docker container sampling exceeded its deadline")]
    SampleDeadline(#[source] tokio::time::error::Elapsed),
    #[error("Docker container inspection exceeded its deadline")]
    InspectionDeadline(#[source] tokio::time::error::Elapsed),
    #[error("Docker omitted the container state")]
    NoState,
    #[error("Docker returned an invalid time")]
    Time(#[from] jiff::Error),
    #[error("Container metrics are unavailable for Docker platform {0}")]
    Platform(String),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SAMPLING]

impl Docker {
    pub fn usage(&self, id: &str) -> impl Stream<Item = Result<Measurements, SampleError>> {
        let frames = async move {
            let container = ContainerState::new(self.api().inspect_container(id, None).await?, Timestamp::now())?;
            let frames = self.api().stats(id, Some(StatsOptions { stream: true, one_shot: false })).map_err(SampleError::from);
            Ok(frames.try_filter_map(move |frame| ready(Measurements::new(frame, Some(&container), None))))
        };
        frames.try_flatten_stream()
    }

    pub async fn statistics(&self, id: &str, previous: Option<&Measurements>, deadline: Instant) -> ContainerUsage {
        let now = Instant::now();
        let sampling = now + deadline.saturating_duration_since(now) / 2;
        let read = async |one_shot, limit| {
            timeout_at(limit, self.api().stats(id, Some(StatsOptions { stream: false, one_shot })).try_next())
                .await
                .map_err(SampleError::SampleDeadline)?
                .map(Option::unwrap_or_default)
                .map_err(SampleError::from)
        };
        let inspecting = async { ContainerState::new(timeout_at(deadline, self.api().inspect_container(id, None)).await.map_err(SampleError::InspectionDeadline)??, Timestamp::now()) };
        let (frame, container) = future::join(read(previous.is_some(), sampling), inspecting).await;
        let blank = matches!(&frame, Ok(frame) if instant(frame.read.as_deref()).is_ok_and(|time| time.is_none()));
        let direct = OptionFuture::from((blank && !stopped(container.as_ref().ok()) && Instant::now() < deadline).then(|| read(true, deadline))).await;
        let build = |sample| Measurements::new(sample, container.as_ref().ok(), previous);
        let sample = match (direct, frame.and_then(build)) {
            (Some(Ok(one_shot)), _) => build(one_shot),
            (Some(Err(error)), Err(SampleError::NoSample)) => Err(error),
            (_, sample) => sample,
        };
        ContainerUsage { container, sample }
    }
}

impl ContainerState {
    pub fn new(inspection: ContainerInspectResponse, received: Timestamp) -> Result<Self, SampleError> {
        let state = inspection.state.unwrap_or_default();
        let health = state.health.unwrap_or_default();
        let host = inspection.host_config.unwrap_or_default();
        let started = instant(state.started_at.as_deref())?;
        let finished = instant(state.finished_at.as_deref())?.filter(|at| Some(*at) >= started);
        let limit = |value: Option<i64>| value.and_then(|value| u64::try_from(value).ok()).filter(|value| *value > 0);
        let period = limit(host.cpu_period).map_or(Duration::from_millis(100), Duration::from_micros);
        let pinned = host.cpuset_cpus.iter().flat_map(|set| set.split(',')).filter_map(|range| {
            let (first, last) = range.split_once('-').unwrap_or((range, range));
            last.parse::<u32>().ok()?.checked_sub(first.parse().ok()?)?.checked_add(1).map(f64::from)
        });
        let cpus = [
            limit(host.nano_cpus).map(|nanos| Duration::from_nanos(nanos).as_secs_f64()),
            limit(host.cpu_quota).map(|quota| Duration::from_micros(quota).div_duration_f64(period)),
            pinned.reduce(|total, count| total + count),
        ];
        Ok(Self {
            time: received,
            status: state.status.filter(|status| *status != ContainerStateStatusEnum::EMPTY).ok_or(SampleError::NoState)?,
            started,
            finished,
            exit_code: state.exit_code.filter(|code| finished.is_some() || *code != 0),
            oom_killed: state.oom_killed,
            start_error: state.error.filter(|error| !error.is_empty()),
            restarts: inspection.restart_count,
            health: health.status.filter(|status| !matches!(status, HealthStatusEnum::EMPTY | HealthStatusEnum::NONE)),
            failing_streak: health.failing_streak,
            network_mode: host.network_mode,
            cpu_limit: cpus.into_iter().flatten().min_by(f64::total_cmp),
            memory_limit_bytes: limit(host.memory),
            task_limit: limit(host.pids_limit),
        })
    }
}

impl Measurements {
    pub fn new(frame: ContainerStatsResponse, container: Option<&ContainerState>, previous: Option<&Self>) -> Result<Option<Self>, SampleError> {
        let time = instant(frame.read.as_deref())?;
        frame.os_type.filter(|platform| !platform.is_empty() && platform != "linux").map_or(Ok(()), |platform| Err(SampleError::Platform(platform)))?;
        (time.is_some() || stopped(container)).then_some(()).ok_or(SampleError::NoSample)?;
        let Some(time) = time else { return Ok(None) };
        let counters = |usage: ContainerCpuUsage| [usage.total_usage, usage.usage_in_usermode, usage.usage_in_kernelmode];
        let cpu = frame.cpu_stats.unwrap_or_default();
        let spent = counters(cpu.cpu_usage.unwrap_or_default());
        let (since, before) = match previous {
            Some(earlier) => (Some(earlier.time), [earlier.cpu_total_ns, earlier.cpu_user_ns, earlier.cpu_system_ns]),
            None => (instant(frame.preread.as_deref())?, counters(frame.precpu_stats.and_then(|stats| stats.cpu_usage).unwrap_or_default())),
        };
        let started = container.and_then(|held| held.started);
        let window = since.filter(|&since| started.is_some_and(|started| started <= since) && since < time && spent.first() >= before.first());
        let cores = |current: Option<u64>, prior: Option<u64>| Some(Duration::from_nanos(current?.checked_sub(prior?)?).div_duration_f64(time.duration_since(window?).unsigned_abs()));
        let ([cpu_total_ns, cpu_user_ns, cpu_system_ns], [total, user, system]) = (spent, before);
        let (total_cores, user_cores, system_cores) = (cores(cpu_total_ns, total), cores(cpu_user_ns, user), cores(cpu_system_ns, system));
        let memory = frame.memory_stats.unwrap_or_default();
        let count = |name: &str| memory.stats.as_ref()?.get(name).copied();
        let major_faults = count("pgmajfault");
        let owned = container.and_then(|held| held.network_mode.as_deref()).is_some_and(|mode| !mode.starts_with("container:") && !matches!(mode, "host" | "none"));
        let transfers = |rows: Vec<ContainerBlkioStatEntry>| {
            let rows = rows.into_iter().map(|row| ContainerBlkioStatEntry { op: row.op.map(|op| op.to_ascii_lowercase()), ..row });
            rows.filter(|row| matches!(row.op.as_deref(), Some("read" | "write"))).collect()
        };
        Ok(Some(Self {
            time,
            cpu_total_ns,
            cpu_user_ns,
            cpu_system_ns,
            cores_since: window.filter(|_| total_cores.or(user_cores).or(system_cores).is_some()),
            total_cores,
            user_cores,
            system_cores,
            online_cpus: cpu.online_cpus,
            throttling: cpu.throttling_data.filter(|data| data.periods > Some(0)),
            memory_bytes: memory.usage,
            working_set_bytes: memory.usage.zip(count("inactive_file")).map(|(usage, inactive)| usage.saturating_sub(inactive)),
            rss_bytes: count("anon"),
            memory_limit_hits: memory.failcnt,
            minor_faults: count("pgfault").zip(major_faults).and_then(|(faults, major)| faults.checked_sub(major)),
            major_faults,
            tasks: frame.pids_stats.and_then(|counts| counts.current),
            networks: frame.networks.filter(|_| owned).map(|networks| networks.into_iter().map(|(name, io)| (name, ContainerNetworkStats { rx_errors: None, tx_errors: None, ..io })).collect()),
            disk_bytes: frame.blkio_stats.and_then(|disks| disks.io_service_bytes_recursive).map(transfers),
        }))
    }
}

const fn stopped(container: Option<&ContainerState>) -> bool { matches!(container, Some(held) if !matches!(held.status, ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::PAUSED)) }

fn instant(text: Option<&str>) -> Result<Option<Timestamp>, SampleError> { Ok(text.filter(|text| !text.is_empty()).map(str::parse::<Timestamp>).transpose()?.filter(|at| *at > Timestamp::UNIX_EPOCH)) }

// --- [PRESENTATION]

impl fmt::Display for ContainerUsage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.container {
            Ok(held) => {
                write!(f, "  Container {}{}{}", held.status, fact(" since ", held.finished.or(held.started), ""), fact(" with exit code ", held.exit_code, ""))?;
                write!(f, "{}{}", fact(" · ", held.oom_killed.filter(|killed| *killed).map(|_| "out of memory kill"), ""), fact(" · start failed: ", held.start_error.as_ref(), ""))?;
                write!(f, "{}{}{}", fact(" · ", held.health, ""), fact(" · failed checks ", held.failing_streak, ""), fact(" · restarts ", held.restarts, ""))?;
                write!(f, "{}{}", fact(" · network ", held.network_mode.as_ref(), ""), fact(" · limit ", held.cpu_limit, " CPUs"))?;
                writeln!(f, "{}{}", fact(" · limit ", held.memory_limit_bytes, " B"), fact(" · limit ", held.task_limit, " tasks"))
            }
            Err(error) => writeln!(f, "  Container inspection failed: {}", Report::new(error)),
        }?;
        match &self.sample {
            Ok(Some(sample)) => {
                let seconds = |nanos: Option<u64>| nanos.map(|nanos| format!("{:.1?}", Duration::from_nanos(nanos)));
                let cores = sample.total_cores.map(|cores| format!("{cores:.2}"));
                let throttled = sample.throttling.as_ref().and_then(|data| Some(format!("{} of {} periods for {}", data.throttled_periods?, data.periods?, seconds(data.throttled_time)?)));
                writeln!(f, "  Sample {}{}", sample.time, fact(" · tasks ", sample.tasks, ""))?;
                write!(f, "  CPU{}{}{}", fact(" ", cores, " cores"), fact(" · user ", seconds(sample.cpu_user_ns), ""), fact(" · system ", seconds(sample.cpu_system_ns), ""))?;
                writeln!(f, "{}{}", fact(" · online CPUs ", sample.online_cpus, ""), fact(" · throttled ", throttled, ""))?;
                write!(f, "  Memory{}{}", fact(" ", sample.memory_bytes, " B"), fact(" · working set ", sample.working_set_bytes, " B"))?;
                writeln!(f, "{}", fact(" · limit hits ", sample.memory_limit_hits, ""))?;
                sample.networks.iter().flatten().try_for_each(|(name, io)| writeln!(f, "  Network {name}{}{}", fact(" received ", io.rx_bytes, " B"), fact(" · transmitted ", io.tx_bytes, " B")))?;
                sample.disk_bytes.iter().flatten().try_for_each(|row| writeln!(f, "  Disk{}{}{}", fact(" ", device(row), ""), fact(" ", row.op.as_ref(), ""), fact(" ", row.value, " B")))
            }
            Ok(None) => Ok(()),
            Err(error) => writeln!(f, "  Container sample failed: {}", Report::new(error)),
        }
    }
}

pub(crate) fn device(row: &ContainerBlkioStatEntry) -> Option<String> { Some(format!("{}:{}", row.major?, row.minor?)) }

fn fact<T: fmt::Display>(before: &str, value: Option<T>, after: &str) -> impl fmt::Display { fmt::from_fn(move |out| value.iter().try_for_each(|value| write!(out, "{before}{value}{after}"))) }

fn outcome<T: Serialize, S: Serializer>(outcome: &Result<T, SampleError>, serializer: S) -> Result<S::Ok, S::Error> {
    match outcome {
        Ok(value) => value.serialize(serializer),
        Err(error) => serializer.collect_map([("error", Report::new(error).to_string())]),
    }
}
