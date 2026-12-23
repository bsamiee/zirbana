#[cfg(feature = "opentelemetry")]
mod metrics;

use core::error::Error;
use core::fmt;
use core::iter::successors;
use core::time::Duration;
use std::collections::BTreeMap;

use bollard::Docker;
use bollard::models::{ContainerBlkioStatEntry, ContainerInspectResponse, ContainerNetworkStats, ContainerStateStatusEnum, ContainerStatsResponse, ContainerThrottlingData, HealthStatusEnum};
use bollard::query_parameters::StatsOptions;
use futures::TryStreamExt;
use futures::future::OptionFuture;
use jiff::Timestamp;
use serde::{Serialize, Serializer};
use tokio::time::{Instant, timeout_at};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Observation {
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
    pub disk_operations: Option<Vec<ContainerBlkioStatEntry>>,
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

pub async fn observe(docker: &Docker, id: &str, deadline: Instant) -> Observation {
    let now = Instant::now();
    let sampling = now + deadline.saturating_duration_since(now) / 2;
    let read = async |one_shot, limit| {
        timeout_at(limit, docker.stats(id, Some(StatsOptions { stream: false, one_shot })).try_next())
            .await
            .map_err(SampleError::SampleDeadline)?
            .map(Option::unwrap_or_default)
            .map_err(SampleError::from)
    };
    let frame = read(false, sampling).await;
    let container = timeout_at(deadline, docker.inspect_container(id, None)).await.map_err(SampleError::InspectionDeadline).and_then(|inspection| ContainerState::new(inspection?, Timestamp::now()));
    let blank = matches!(&frame, Ok(frame) if instant(frame.read.as_deref()).is_ok_and(|time| time.is_none()));
    let direct = OptionFuture::from((blank && !stopped(container.as_ref().ok()) && Instant::now() < deadline).then(|| read(true, deadline))).await;
    let build = |sample| Measurements::new(sample, container.as_ref().ok());
    let sample = match (direct, frame.and_then(build)) {
        (Some(Ok(one_shot)), _) => build(one_shot),
        (Some(Err(error)), Err(SampleError::NoSample)) => Err(error),
        (_, sample) => sample,
    };
    Observation { container, sample }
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
    pub fn new(frame: ContainerStatsResponse, container: Option<&ContainerState>) -> Result<Option<Self>, SampleError> {
        let (time, previous) = (instant(frame.read.as_deref())?, instant(frame.preread.as_deref())?);
        frame.os_type.filter(|platform| !platform.is_empty() && platform != "linux").map_or(Ok(()), |platform| Err(SampleError::Platform(platform)))?;
        (time.is_some() || stopped(container)).then_some(()).ok_or(SampleError::NoSample)?;
        Ok(time.map(|time| {
            let cpu = frame.cpu_stats.unwrap_or_default();
            let (spent, before) = (cpu.cpu_usage.unwrap_or_default(), frame.precpu_stats.and_then(|stats| stats.cpu_usage).unwrap_or_default());
            let started = container.and_then(|held| held.started);
            let reset = spent.total_usage.zip(before.total_usage).is_some_and(|(now, old)| now < old);
            let window = previous.zip(started).and_then(|(since, started)| (!reset && started <= since && since < time).then_some(since));
            let cores = |current: Option<u64>, prior: Option<u64>| Some(Duration::from_nanos(current?.checked_sub(prior?)?).div_duration_f64(time.duration_since(window?).unsigned_abs()));
            let (total_cores, user_cores, system_cores) =
                (cores(spent.total_usage, before.total_usage), cores(spent.usage_in_usermode, before.usage_in_usermode), cores(spent.usage_in_kernelmode, before.usage_in_kernelmode));
            let cores_since = window.filter(|_| total_cores.is_some() || user_cores.is_some() || system_cores.is_some());
            let memory = frame.memory_stats.unwrap_or_default();
            let stats = memory.stats.as_ref();
            let count = |names: [&str; 2]| names.into_iter().find_map(|name| stats?.get(name).copied());
            let major_faults = count(["total_pgmajfault", "pgmajfault"]);
            let minor_faults = [("total_pgfault", "total_pgmajfault"), ("pgfault", "pgmajfault")]
                .into_iter()
                .find_map(|(all, major)| stats?.get(all).copied().zip(stats?.get(major).copied()))
                .and_then(|(faults, major)| faults.checked_sub(major));
            let owned = container.and_then(|held| held.network_mode.as_deref()).is_some_and(|mode| !mode.starts_with("container:") && !matches!(mode, "host" | "none"));
            let disks = frame.blkio_stats.unwrap_or_default();
            let transfers = |rows: Vec<ContainerBlkioStatEntry>| {
                let rows = rows.into_iter().map(|row| ContainerBlkioStatEntry { op: row.op.map(|op| op.to_ascii_lowercase()), ..row });
                rows.filter(|row| matches!(row.op.as_deref(), Some("read" | "write"))).collect()
            };
            Self {
                time,
                cpu_total_ns: spent.total_usage,
                cpu_user_ns: spent.usage_in_usermode,
                cpu_system_ns: spent.usage_in_kernelmode,
                cores_since,
                total_cores,
                user_cores,
                system_cores,
                online_cpus: cpu.online_cpus,
                throttling: cpu.throttling_data.filter(|data| data.periods > Some(0)),
                memory_bytes: memory.usage,
                working_set_bytes: memory.usage.zip(count(["total_inactive_file", "inactive_file"])).map(|(usage, inactive)| usage.saturating_sub(inactive)),
                rss_bytes: count(["total_rss", "anon"]),
                memory_limit_hits: memory.failcnt,
                minor_faults,
                major_faults,
                tasks: frame.pids_stats.and_then(|counts| counts.current),
                networks: frame.networks.filter(|_| owned).map(|networks| networks.into_iter().map(|(name, io)| (name, ContainerNetworkStats { rx_errors: None, tx_errors: None, ..io })).collect()),
                disk_bytes: disks.io_service_bytes_recursive.map(transfers),
                disk_operations: disks.io_serviced_recursive.map(transfers),
            }
        }))
    }
}

const fn stopped(container: Option<&ContainerState>) -> bool { matches!(container, Some(held) if !matches!(held.status, ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::PAUSED)) }

fn instant(text: Option<&str>) -> Result<Option<Timestamp>, SampleError> { Ok(text.filter(|text| !text.is_empty()).map(str::parse::<Timestamp>).transpose()?.filter(|at| *at > Timestamp::UNIX_EPOCH)) }

// --- [PRESENTATION]

impl fmt::Display for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.container {
            Ok(held) => {
                write!(f, "  Container {}{}{}", held.status, fact(" since ", held.finished.or(held.started), ""), fact(" with exit code ", held.exit_code, ""))?;
                write!(f, "{}{}", fact(" · ", held.oom_killed.filter(|killed| *killed).map(|_| "out of memory kill"), ""), fact(" · start failed: ", held.start_error.as_ref(), ""))?;
                write!(f, "{}{}{}", fact(" · ", held.health, ""), fact(" · failed checks ", held.failing_streak, ""), fact(" · restarts ", held.restarts, ""))?;
                write!(f, "{}{}", fact(" · network ", held.network_mode.as_ref(), ""), fact(" · limit ", held.cpu_limit, " CPUs"))?;
                writeln!(f, "{}{}", fact(" · limit ", held.memory_limit_bytes, " B"), fact(" · limit ", held.task_limit, " tasks"))
            }
            Err(error) => writeln!(f, "  Container inspection failed: {}", causes(error)),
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
                [(" B", &sample.disk_bytes), (" operations", &sample.disk_operations)].into_iter().try_for_each(|(unit, rows)| {
                    rows.iter().flatten().try_for_each(|row| writeln!(f, "  Disk{}{}{}", fact(" ", device(row), ""), fact(" ", row.op.as_ref(), ""), fact(" ", row.value, unit)))
                })
            }
            Ok(None) => Ok(()),
            Err(error) => writeln!(f, "  Container sample failed: {}", causes(error)),
        }
    }
}

fn device(row: &ContainerBlkioStatEntry) -> Option<String> { Some(format!("{}:{}", row.major?, row.minor?)) }

fn fact<T: fmt::Display>(before: &str, value: Option<T>, after: &str) -> impl fmt::Display { fmt::from_fn(move |out| value.iter().try_for_each(|value| write!(out, "{before}{value}{after}"))) }

fn outcome<T: Serialize, S: Serializer>(outcome: &Result<T, SampleError>, serializer: S) -> Result<S::Ok, S::Error> {
    match outcome {
        Ok(value) => value.serialize(serializer),
        Err(error) => serializer.collect_map([("error", causes(error))]),
    }
}

fn causes(error: &(dyn Error + 'static)) -> String { successors(Some(error), |&cause| cause.source()).map(ToString::to_string).collect::<Vec<_>>().join(": ") }
