use core::fmt;
use core::time::Duration;
use std::env;

use jiff::Timestamp;
use opentelemetry::{InstrumentationScope, KeyValue};
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, CONTAINER_NAME, CPU_MODE, DISK_IO_DIRECTION, HOST_NAME, NETWORK_INTERFACE_NAME, NETWORK_IO_DIRECTION};
use opentelemetry_semantic_conventions::metric::{CONTAINER_CPU_TIME, CONTAINER_DISK_IO, CONTAINER_MEMORY_USAGE, CONTAINER_MEMORY_WORKING_SET, CONTAINER_NETWORK_IO};
use prost::Message;
use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use crate::{Measurements, MetricsError, Observation, Postgres, Snapshot};

// --- [SETTINGS] ------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct ExportOptions {
    pub protocol: Option<String>,
    pub metrics_endpoint: Option<String>,
    pub endpoint: Option<String>,
    pub timeout_ms: Option<String>,
    pub headers: Option<String>,
}

impl fmt::Debug for ExportOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ExportOptions").field("protocol", &self.protocol).field("timeout_ms", &self.timeout_ms).finish_non_exhaustive()
    }
}

impl ExportOptions {
    #[must_use]
    pub fn from_env() -> Self {
        let env = |key| env::var(key).ok().filter(|value| !value.is_empty());
        let setting = |signal, global| env(signal).or_else(|| env(global));
        Self {
            protocol: setting("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "OTEL_EXPORTER_OTLP_PROTOCOL"),
            metrics_endpoint: env("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"),
            endpoint: env("OTEL_EXPORTER_OTLP_ENDPOINT"),
            timeout_ms: setting("OTEL_EXPORTER_OTLP_METRICS_TIMEOUT", "OTEL_EXPORTER_OTLP_TIMEOUT"),
            headers: setting("OTEL_EXPORTER_OTLP_METRICS_HEADERS", "OTEL_EXPORTER_OTLP_HEADERS"),
        }
    }
}

// --- [TRANSPORT] -----------------------------------------------------------------------

pub async fn export<'sample>(settings: ExportOptions, snapshots: impl IntoIterator<Item = (&'sample Snapshot, Option<&'sample str>)>) -> Result<Option<String>, MetricsError> {
    let resource_metrics = snapshots
        .into_iter()
        .flat_map(|(snapshot, host)| {
            let resource = opentelemetry_sdk::Resource::builder().with_attributes(host.map(|name| KeyValue::new(HOST_NAME, name.to_owned()))).build();
            snapshot.otlp(&resource).resource_metrics
        })
        .collect::<Vec<_>>();
    if resource_metrics.is_empty() {
        return Ok(None);
    }
    let ExportOptions { protocol, metrics_endpoint, endpoint, timeout_ms, headers } = settings;
    match protocol.as_deref() {
        Some("http/protobuf") | None => Ok(()),
        Some(protocol) => Err(MetricsError::Protocol(protocol.to_owned())),
    }?;
    let endpoint = match metrics_endpoint.as_deref() {
        Some(signal) => Url::parse(signal)?,
        None => {
            let mut base = Url::parse(endpoint.as_deref().unwrap_or("http://localhost:4318"))?;
            base.path_segments_mut().map_err(|()| MetricsError::Endpoint)?.pop_if_empty().extend(["v1", "metrics"]);
            base
        }
    };
    let timeout = timeout_ms.as_deref().map(str::parse).transpose()?.map_or(Duration::from_secs(10), Duration::from_millis);
    let headers = headers
        .iter()
        .flat_map(|value| value.split_terminator(','))
        .map(|header| {
            let (name, value) = header.trim().split_once('=').ok_or(MetricsError::Headers)?;
            let value = percent_encoding::percent_decode_str(value.trim()).decode_utf8().map_err(|_| MetricsError::Headers)?;
            Ok::<_, MetricsError>((HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| MetricsError::Headers)?, HeaderValue::from_str(&value).map_err(|_| MetricsError::Headers)?))
        })
        .collect::<Result<HeaderMap, _>>()?;
    let request = ExportMetricsServiceRequest { resource_metrics };
    let body = reqwest::Client::builder()
        .timeout(timeout)
        .build()?
        .post(endpoint)
        .headers(headers)
        .header(CONTENT_TYPE, "application/x-protobuf")
        .body(request.encode_to_vec())
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let response = ExportMetricsServiceResponse::decode(body)?;
    match response.partial_success {
        Some(partial) if partial.rejected_data_points != 0 => Err(MetricsError::Rejected { points: partial.rejected_data_points, message: partial.error_message }),
        Some(partial) => Ok((!partial.error_message.is_empty()).then_some(partial.error_message)),
        None => Ok(None),
    }
}

// --- [METRICS] -------------------------------------------------------------------------

impl Snapshot {
    #[must_use]
    pub fn otlp(&self, resource: &opentelemetry_sdk::Resource) -> ExportMetricsServiceRequest {
        let project = "zirbana.project";
        let base = || {
            resource
                .iter()
                .filter(|(key, _)| !matches!(key.as_str(), CONTAINER_ID | CONTAINER_NAME) && key.as_str() != project)
                .map(|(key, value)| KeyValue::new(key.clone(), value.clone()))
                .chain([KeyValue::new(project, self.project.clone())])
        };
        let scope = InstrumentationScope::builder(env!("CARGO_PKG_NAME")).with_version(env!("CARGO_PKG_VERSION")).build();
        ExportMetricsServiceRequest {
            resource_metrics: self
                .containers
                .iter()
                .filter_map(|(id, container)| {
                    let mut metrics = match &container.status {
                        Observation::Sampled { metrics } => unix_nanos(metrics.time).map_or_else(Vec::new, |time| metrics.otlp(time)),
                        Observation::Unavailable { .. } | Observation::Failed { .. } => Vec::new(),
                    };
                    metrics.extend(container.postgres.iter().flat_map(|server| server.otlp()));
                    (!metrics.is_empty()).then(|| {
                        let identity = [Some(KeyValue::new(CONTAINER_ID, id.clone())), container.name.as_ref().map(|name| KeyValue::new(CONTAINER_NAME, name.clone()))];
                        let attributes = Attributes::from(base().chain(identity.into_iter().flatten())).0;
                        ResourceMetrics {
                            resource: Some(Resource { attributes, ..Resource::default() }),
                            scope_metrics: vec![ScopeMetrics { scope: Some((&scope, None).into()), metrics, ..ScopeMetrics::default() }],
                            schema_url: resource.schema_url().unwrap_or_default().to_owned(),
                        }
                    })
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy)]
struct Series {
    time: u64,
    start: u64,
    name: &'static str,
    unit: &'static str,
}

impl Series {
    fn since(self, start: Option<Timestamp>) -> Self { Self { start: start.and_then(unix_nanos).filter(|at| *at < self.time).unwrap_or_default(), ..self } }

    fn metric(self, data_points: Vec<NumberDataPoint>, monotonic: Option<bool>) -> Option<Metric> {
        (!data_points.is_empty()).then(|| Metric {
            name: self.name.to_owned(),
            unit: self.unit.to_owned(),
            data: Some(match monotonic {
                Some(is_monotonic) => Data::Sum(Sum { data_points, is_monotonic, aggregation_temporality: AggregationTemporality::Cumulative.into() }),
                None => Data::Gauge(Gauge { data_points }),
            }),
            ..Metric::default()
        })
    }

    fn reading(self, value: Value, kind: Option<bool>) -> Option<Metric> { self.metric(vec![self.point(value, [])], kind) }

    fn point(self, value: Value, attributes: impl IntoIterator<Item = KeyValue>) -> NumberDataPoint {
        NumberDataPoint { attributes: Attributes::from(attributes).0, time_unix_nano: self.time, start_time_unix_nano: self.start, value: Some(value), ..NumberDataPoint::default() }
    }
}

impl Measurements {
    fn otlp(&self, time: u64) -> Vec<Metric> {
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
        let network = |name, unit, count: fn(&crate::Traffic) -> Option<u64>| {
            let network = series(name, unit);
            let points = self
                .networks
                .iter()
                .flat_map(|interfaces| {
                    interfaces.iter().flat_map(|(interface, io)| {
                        [("receive", &io.receive), ("transmit", &io.transmit)].into_iter().filter_map(move |(direction, traffic)| {
                            count(traffic).map(|value| network.point(number(value), [KeyValue::new(NETWORK_INTERFACE_NAME, interface.clone()), KeyValue::new(NETWORK_IO_DIRECTION, direction)]))
                        })
                    })
                })
                .collect();
            network.metric(points, Some(true))
        };
        let disk = |name, unit, devices: &Option<std::collections::BTreeMap<String, crate::DeviceIo>>| {
            let disk = cgroup(name, unit);
            let points = devices
                .iter()
                .flat_map(|devices| {
                    devices.iter().flat_map(|(device, io)| {
                        [("read", io.read), ("write", io.write)].into_iter().filter_map(move |(direction, reading)| {
                            reading.map(|value| disk.point(number(value), [KeyValue::new("system.device.name", device.clone()), KeyValue::new(DISK_IO_DIRECTION, direction)]))
                        })
                    })
                })
                .collect();
            disk.metric(points, Some(true))
        };
        [
            cpu.metric(cpu_points, Some(true)),
            self.cpu.total_ns.and_then(|value| cgroup("zirbana.container.cpu.total_time", "s").reading(cpu_time(value), Some(true))),
            self.cpu.periods.and_then(|value| cgroup("zirbana.container.cpu.periods", "{period}").reading(number(value), Some(true))),
            self.cpu.throttled_ns.and_then(|value| cgroup("zirbana.container.cpu.throttled", "s").reading(cpu_time(value), Some(true))),
            self.cpu.throttled_periods.and_then(|value| cgroup("zirbana.container.cpu.throttled_periods", "{period}").reading(number(value), Some(true))),
            self.memory.limit_hits.and_then(|value| cgroup("zirbana.container.memory.limit_hits", "{event}").reading(number(value), Some(true))),
            memory(CONTAINER_MEMORY_USAGE, self.memory.usage_bytes, Some(false)),
            memory(CONTAINER_MEMORY_WORKING_SET, self.memory.working_set_bytes, Some(false)),
            memory("zirbana.container.memory.limit", self.memory.limit_bytes, None),
            network(CONTAINER_NETWORK_IO, "By", |traffic| traffic.bytes),
            network("zirbana.container.network.packets", "{packet}", |traffic| traffic.packets),
            network("zirbana.container.network.errors", "{error}", |traffic| traffic.errors),
            network("zirbana.container.network.dropped", "{packet}", |traffic| traffic.dropped),
            disk(CONTAINER_DISK_IO, "By", &self.block_io.bytes),
            disk("zirbana.container.disk.operations", "{operation}", &self.block_io.operations),
            self.tasks.and_then(|value| series("zirbana.container.tasks", "{task}").reading(number(value), None)),
            self.task_limit.filter(|limit| *limit != 0).and_then(|value| series("zirbana.container.tasks.limit", "{task}").reading(number(value), None)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

impl Postgres {
    fn otlp(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let lock = self.oldest_lock_wait;
            let gauges = [
                ("postgresql.connection.max", "{connection}", Some(self.max_connections)),
                ("zirbana.postgresql.clients", "{connection}", Some(self.clients)),
                ("zirbana.postgresql.active", "{connection}", Some(self.active)),
                ("zirbana.postgresql.blocked", "{connection}", Some(self.blocked)),
                ("zirbana.postgresql.idle_in_transaction", "{connection}", Some(self.idle_in_transaction)),
                ("zirbana.postgresql.oldest_transaction", "ms", self.oldest_transaction_ms),
                ("zirbana.postgresql.oldest_statement", "ms", self.oldest_statement_ms),
                ("zirbana.postgresql.oldest_lock_wait", "ms", lock.map(|wait| wait.wait_ms)),
                ("zirbana.postgresql.oldest_lock_wait.blocking_backends", "{backend}", lock.map(|wait| wait.blocking_backends)),
                ("zirbana.postgresql.oldest_lock_wait.prepared_blocker", "1", lock.map(|wait| u64::from(wait.prepared_blocker))),
                ("zirbana.postgresql.oldest_lock_wait.oldest_blocker_transaction", "ms", lock.and_then(|wait| wait.oldest_blocker_transaction_ms)),
                ("zirbana.postgresql.standby", "1", Some(u64::from(self.standby))),
                ("zirbana.postgresql.replicas", "{replica}", Some(self.replicas)),
                ("zirbana.postgresql.streaming_replicas", "{replica}", Some(self.streaming_replicas)),
                ("zirbana.postgresql.wal_receiver_streaming", "1", self.standby.then(|| u64::from(self.wal_receiver.as_deref() == Some("streaming")))),
                ("zirbana.postgresql.inactive_slots", "{slot}", Some(self.inactive_slots)),
                ("zirbana.postgresql.invalid_slots", "{slot}", Some(self.invalid_slots)),
                ("zirbana.postgresql.replay_backlog", "By", self.replay_backlog_bytes),
                ("zirbana.postgresql.retained_wal", "By", self.retained_wal_bytes),
                ("zirbana.postgresql.safe_wal", "By", self.safe_wal_bytes),
                ("zirbana.postgresql.vacuums", "{operation}", Some(self.vacuums)),
                ("zirbana.postgresql.repacks", "{operation}", Some(self.repacks)),
                ("zirbana.postgresql.index_builds", "{operation}", Some(self.index_builds)),
                ("zirbana.postgresql.base_backups", "{operation}", Some(self.backups)),
                ("zirbana.postgresql.pending_restart", "{setting}", Some(self.pending_restart)),
            ]
            .into_iter()
            .filter_map(move |(name, unit, value)| series(name, unit).reading(number(value?), None));
            let waits = series("zirbana.postgresql.active_waiting", "{connection}");
            let waits = waits.metric(self.wait_events.iter().map(|(class, count)| waits.point(number(*count), [KeyValue::new("postgresql.wait.class", class.clone())])).collect(), None);
            let locks =
                [("zirbana.postgresql.lock.completed_waits", "{wait}", false), ("zirbana.postgresql.lock.completed_wait_time", "us", true)].into_iter().filter_map(move |(name, unit, duration)| {
                    let metric = series(name, unit);
                    let points = self
                        .lock_waits
                        .iter()
                        .map(|(kind, stats)| {
                            let value = if duration { stats.wait_microseconds } else { stats.waits };
                            metric.since(stats.reset).point(number(value), [KeyValue::new("postgresql.lock.type", kind.clone())])
                        })
                        .collect();
                    metric.metric(points, Some(true))
                });
            gauges.chain(waits).chain(locks)
        })
    }
}

fn unix_nanos(time: Timestamp) -> Option<u64> { u64::try_from(time.as_nanosecond()).ok() }

#[expect(clippy::cast_precision_loss, reason = "OTLP numeric points hold a signed integer or a double")]
fn number(value: u64) -> Value { i64::try_from(value).map_or(Value::AsDouble(value as f64), Value::AsInt) }
