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
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{CPU_MODE, DISK_IO_DIRECTION, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, SYSTEM_DEVICE, SYSTEM_PAGING_FAULT_TYPE};
use opentelemetry_semantic_conventions::metric::{
    CONTAINER_CPU_TIME, CONTAINER_CPU_USAGE, CONTAINER_DISK_IO, CONTAINER_MEMORY_AVAILABLE, CONTAINER_MEMORY_PAGING_FAULTS, CONTAINER_MEMORY_RSS, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET,
    CONTAINER_NETWORK_IO, CONTAINER_UPTIME,
};
use serde::{Serialize, Serializer};
use tokio::time::{Instant, timeout_at};

use crate::errors::ContainerFailure;
use crate::measurements::{Series, number};
use crate::otlp::unix_nanos;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Observation {
    #[serde(serialize_with = "outcome")]
    pub container: Result<Container, ContainerFailure>,
    #[serde(serialize_with = "outcome")]
    pub sample: Result<Option<Measurements>, ContainerFailure>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Container {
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

// --- [OBSERVATION] ---------------------------------------------------------------------

pub async fn observe(docker: &Docker, id: &str, deadline: Instant) -> Observation {
    let now = Instant::now();
    let sampling = now + deadline.saturating_duration_since(now) / 2;
    let read = async |one_shot, limit| {
        timeout_at(limit, docker.stats(id, Some(StatsOptions { stream: false, one_shot })).try_next())
            .await
            .map_err(ContainerFailure::SampleDeadline)?
            .map(Option::unwrap_or_default)
            .map_err(ContainerFailure::from)
    };
    let frame = read(false, sampling).await;
    let container = timeout_at(deadline, docker.inspect_container(id, None)).await.map_err(ContainerFailure::InspectionDeadline).and_then(|inspection| Container::new(inspection?, Timestamp::now()));
    let blank = matches!(&frame, Ok(frame) if instant(frame.read.as_deref()).is_ok_and(|time| time.is_none()));
    let direct = OptionFuture::from((blank && !stopped(container.as_ref().ok()) && Instant::now() < deadline).then(|| read(true, deadline))).await;
    let build = |sample| Measurements::new(sample, container.as_ref().ok());
    let sample = match (direct, frame.and_then(build)) {
        (Some(Ok(one_shot)), _) => build(one_shot),
        (Some(Err(error)), Err(ContainerFailure::NoSample)) => Err(error),
        (_, sample) => sample,
    };
    Observation { container, sample }
}

impl Container {
    pub fn new(inspection: ContainerInspectResponse, received: Timestamp) -> Result<Self, ContainerFailure> {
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
            status: state.status.filter(|status| *status != ContainerStateStatusEnum::EMPTY).ok_or(ContainerFailure::NoState)?,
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
    pub fn new(frame: ContainerStatsResponse, container: Option<&Container>) -> Result<Option<Self>, ContainerFailure> {
        let (time, previous) = (instant(frame.read.as_deref())?, instant(frame.preread.as_deref())?);
        frame.os_type.filter(|platform| !platform.is_empty() && platform != "linux").map_or(Ok(()), |platform| Err(ContainerFailure::Platform(platform)))?;
        (time.is_some() || stopped(container)).then_some(()).ok_or(ContainerFailure::NoSample)?;
        Ok(time.map(|time| {
            let cpu = frame.cpu_stats.unwrap_or_default();
            let (spent, before) = (cpu.cpu_usage.unwrap_or_default(), frame.precpu_stats.and_then(|stats| stats.cpu_usage).unwrap_or_default());
            let started = container.and_then(|held| held.started);
            let reset = spent.total_usage.zip(before.total_usage).is_some_and(|(now, old)| now < old);
            let window = previous.zip(started).and_then(|(since, started)| (!reset && started <= since && since < time).then_some(since));
            let cores = |current: Option<u64>, prior: Option<u64>| Some(Duration::from_nanos(current?.checked_sub(prior?)?).div_duration_f64(time.duration_since(window?).unsigned_abs()));
            let (total_cores, user_cores, system_cores) = (
                cores(spent.total_usage, before.total_usage),
                cores(spent.usage_in_usermode, before.usage_in_usermode),
                cores(spent.usage_in_kernelmode, before.usage_in_kernelmode),
            );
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

const fn stopped(container: Option<&Container>) -> bool { matches!(container, Some(held) if !matches!(held.status, ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::PAUSED)) }

fn instant(text: Option<&str>) -> Result<Option<Timestamp>, ContainerFailure> {
    Ok(text.filter(|text| !text.is_empty()).map(str::parse::<Timestamp>).transpose()?.filter(|at| *at > Timestamp::UNIX_EPOCH))
}

// --- [TELEMETRY] -----------------------------------------------------------------------

impl Observation {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let container = self.container.as_ref().ok();
        container.into_iter().flat_map(Container::metrics).chain(self.sample.iter().flatten().flat_map(move |sample| sample.metrics(container)))
    }
}

impl Container {
    fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(|time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let among = |name, unit, key: &'static str, current: &str, states: &[&'static str]| {
                metric(series(name, unit), Some(false), states.iter().map(|state| ([KeyValue::new(key, *state)], Some(Value::AsInt((*state == current).into())))))
            };
            let lifecycle = ["created", "running", "paused", "restarting", "removing", "exited", "dead", "stopping", "stopped"];
            let states = [
                among("container.state.status", "{status}", "container.state.status", self.status.as_ref(), &lifecycle),
                self.health.and_then(|health| among("container.state.health.status", "{container}", "container.state.health.state", health.as_ref(), &["starting", "healthy", "unhealthy"])),
            ];
            let readings = [
                ("container.restarts", "{restarts}", Some(true), self.restarts.map(Value::AsInt)),
                ("container.cpu.limit", "{cpus}", None, self.cpu_limit.map(Value::AsDouble)),
                ("container.memory.usage.limit", "By", Some(false), self.memory_limit_bytes.map(number)),
                ("container.pids.limit", "{pids}", Some(false), self.task_limit.map(number)),
            ];
            readings.into_iter().filter_map(move |(name, unit, kind, value)| series(name, unit).reading(value?, kind)).chain(states.into_iter().flatten())
        })
    }
}

impl Measurements {
    fn metrics(&self, container: Option<&Container>) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let started = container.and_then(|held| held.started).filter(|at| *at < self.time);
            let series = move |name, unit| Series { time, start: 0, name, unit }.since(started);
            let seconds = |nanos: Option<u64>| nanos.map(|nanos| Value::AsDouble(Duration::from_nanos(nanos).as_secs_f64()));
            let throttling = |count: fn(&ContainerThrottlingData) -> Option<u64>| self.throttling.as_ref().and_then(count).map(number);
            let available = container.and_then(|held| held.memory_limit_bytes).zip(self.working_set_bytes).map(|(limit, used)| limit.saturating_sub(used));
            let cores = |cores: Option<f64>| cores.map(Value::AsDouble);
            let split = |whole, kind, key: &'static str, parts: [(&'static str, Option<Value>); 2]| metric(whole, kind, parts.map(|(part, value)| ([KeyValue::new(key, part)], value)));
            let network = |name, unit, counts: fn(&ContainerNetworkStats) -> [(&'static str, Option<u64>); 2]| {
                let interfaces = self.networks.iter().flatten().map(|(interface, io)| (interface.clone(), counts(io)));
                series(name, unit).since(None).directions(NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION, interfaces)
            };
            let disk = |name, unit, rows: &Option<Vec<ContainerBlkioStatEntry>>| {
                let points = rows.iter().flatten().filter_map(|row| Some(([KeyValue::new(SYSTEM_DEVICE, device(row)?), KeyValue::new(DISK_IO_DIRECTION, row.op.clone()?)], row.value.map(number))));
                metric(series(name, unit), Some(true), points)
            };
            let attributed = [
                split(series(CONTAINER_CPU_TIME, "s"), Some(true), CPU_MODE, [("user", seconds(self.cpu_user_ns)), ("system", seconds(self.cpu_system_ns))]),
                split(series(CONTAINER_CPU_USAGE, "{cpu}").since(self.cores_since), None, CPU_MODE, [("user", cores(self.user_cores)), ("system", cores(self.system_cores))]),
                split(series(CONTAINER_MEMORY_PAGING_FAULTS, "{fault}"), Some(true), SYSTEM_PAGING_FAULT_TYPE, [("minor", self.minor_faults.map(number)), ("major", self.major_faults.map(number))]),
                network(CONTAINER_NETWORK_IO, "By", |io| [("receive", io.rx_bytes), ("transmit", io.tx_bytes)]),
                network("container.network.packet.count", "{packet}", |io| [("receive", io.rx_packets), ("transmit", io.tx_packets)]),
                network("container.network.packet.dropped", "{packet}", |io| [("receive", io.rx_dropped), ("transmit", io.tx_dropped)]),
                disk(CONTAINER_DISK_IO, "By", &self.disk_bytes),
                disk("container.disk.operations", "{operation}", &self.disk_operations),
            ];
            let readings = [
                (CONTAINER_UPTIME, "s", None, started.map(|at| Value::AsDouble(self.time.duration_since(at).as_secs_f64()))),
                ("container.cpu.logical.count", "{cpus}", None, self.online_cpus.map(|count| Value::AsInt(count.into()))),
                ("container.cpu.throttling_data.periods", "{periods}", Some(true), throttling(|data| data.periods)),
                ("container.cpu.throttling_data.throttled_periods", "{periods}", Some(true), throttling(|data| data.throttled_periods)),
                ("container.cpu.throttling_data.throttled_time", "ns", Some(true), throttling(|data| data.throttled_time)),
                (CONTAINER_MEMORY_USAGE, "By", Some(false), self.memory_bytes.map(number)),
                (CONTAINER_MEMORY_WORKING_SET, "By", Some(false), self.working_set_bytes.map(number)),
                (CONTAINER_MEMORY_RSS, "By", Some(false), self.rss_bytes.map(number)),
                (CONTAINER_MEMORY_AVAILABLE, "By", Some(false), available.map(number)),
                ("container.memory.fails", "{fails}", Some(true), self.memory_limit_hits.map(number)),
                ("container.pids.count", "{pids}", Some(false), self.tasks.map(number)),
            ];
            readings.into_iter().filter_map(move |(name, unit, kind, value)| series(name, unit).reading(value?, kind)).chain(attributed.into_iter().flatten())
        })
    }
}

fn metric<const N: usize>(series: Series, kind: Option<bool>, points: impl IntoIterator<Item = ([KeyValue; N], Option<Value>)>) -> Option<Metric> {
    series.metric(points.into_iter().filter_map(|(attributes, value)| Some(series.point(value?, attributes))).collect(), kind)
}

fn device(row: &ContainerBlkioStatEntry) -> Option<String> { Some(format!("{}:{}", row.major?, row.minor?)) }

// --- [PRESENTATION] --------------------------------------------------------------------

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

fn fact<T: fmt::Display>(before: &str, value: Option<T>, after: &str) -> impl fmt::Display { fmt::from_fn(move |out| value.iter().try_for_each(|value| write!(out, "{before}{value}{after}"))) }

fn outcome<T: Serialize, S: Serializer>(outcome: &Result<T, ContainerFailure>, serializer: S) -> Result<S::Ok, S::Error> {
    match outcome {
        Ok(value) => value.serialize(serializer),
        Err(error) => serializer.collect_map([("error", causes(error))]),
    }
}

fn causes(error: &(dyn Error + 'static)) -> String { successors(Some(error), |&cause| cause.source()).map(ToString::to_string).collect::<Vec<_>>().join(": ") }
