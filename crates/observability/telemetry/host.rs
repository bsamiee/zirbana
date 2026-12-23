use core::time::Duration;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::metric::{SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_MEMORY_LIMIT, SYSTEM_MEMORY_LINUX_AVAILABLE};
use serde::Serialize;

use crate::measurements::{Series, number};
use crate::otlp::unix_nanos;

#[derive(Debug, Clone, Serialize)]
pub struct Host {
    pub observed: Timestamp,
    pub logical_cpus: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub available_memory_bytes: Option<u64>,
    pub pressure: Vec<Pressure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pressure {
    pub resource: String,
    pub some: Stall,
    pub full: Option<Stall>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Stall {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub stalled: Duration,
}

impl Host {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.observed).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let capacity = [(SYSTEM_CPU_LOGICAL_COUNT, "{cpu}", self.logical_cpus), (SYSTEM_MEMORY_LIMIT, "By", self.memory_bytes), (SYSTEM_MEMORY_LINUX_AVAILABLE, "By", self.available_memory_bytes)]
                .into_iter()
                .filter_map(move |(name, unit, amount)| series(name, unit).reading(number(amount?), Some(false)));
            let entries = || {
                self.pressure
                    .iter()
                    .flat_map(|pressure| [("some", Some(pressure.some)), ("full", pressure.full)].into_iter().filter_map(move |(scope, stall)| Some((&pressure.resource, scope, stall?))))
            };
            let labels = |resource: &str, scope| [KeyValue::new("system.linux.pressure.resource", resource.to_owned()), KeyValue::new("system.linux.pressure.scope", scope)];
            let average = series("system.linux.pressure.average", "1");
            let average = average.metric(
                entries()
                    .flat_map(|(resource, scope, stall)| {
                        [(10_i64, stall.avg10), (60, stall.avg60), (300, stall.avg300)].into_iter()
                            .filter(|(_, percent)| percent.is_finite() && *percent >= 0.0)
                            .map(move |(window, percent)| average.point(Value::AsDouble(percent / 100.0), labels(resource, scope).into_iter().chain([KeyValue::new("system.linux.pressure.window", window)])))
                    })
                    .collect(),
                None,
            );
            let stalled = series("system.linux.pressure.stall_time", "s");
            let stalled = stalled.metric(entries().map(|(resource, scope, stall)| stalled.point(Value::AsDouble(stall.stalled.as_secs_f64()), labels(resource, scope))).collect(), Some(true));
            capacity.chain(average).chain(stalled)
        })
    }
}
