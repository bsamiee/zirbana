use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::SYSTEM_MEMORY_STATE;
use opentelemetry_semantic_conventions::metric::{SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_MEMORY_LIMIT, SYSTEM_MEMORY_USAGE, SYSTEM_MEMORY_UTILIZATION};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::unix_nanos;

use crate::facts::{Host, PressureResource};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub fn metrics(&self, observed: Timestamp) -> impl Iterator<Item = Metric> {
        unix_nanos(observed).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let cpus = self.cpus.0.as_ref().ok().and_then(|count| series(SYSTEM_CPU_LOGICAL_COUNT, "{cpu}").reading(number(count.get().into()), Instrument::UpDownCounter));
            let memory = self.memory.0.as_ref().ok().into_iter().flat_map(move |memory| {
                let total = memory.total.get();
                let states = memory.available.map(|available| [("used", total.saturating_sub(available)), ("available", available)]);
                let split = |whole: Series, instrument, value: fn(u64, u64) -> Value| {
                    let points = states.into_iter().flatten().map(|(state, bytes)| whole.point(value(bytes, total), [KeyValue::new(SYSTEM_MEMORY_STATE, state)]));
                    whole.metric(points.collect(), instrument)
                };
                let limit = series(SYSTEM_MEMORY_LIMIT, "By").reading(number(total), Instrument::UpDownCounter);
                let usage = split(series(SYSTEM_MEMORY_USAGE, "By"), Instrument::UpDownCounter, |bytes, _| number(bytes));
                [limit, usage, split(series(SYSTEM_MEMORY_UTILIZATION, "1"), Instrument::Gauge, ratio)]
            });
            let pressure = self.pressure.iter().filter_map(|(resource, pressure)| Some((resource, pressure.0.as_ref().ok()?))).flat_map(|(resource, pressure)| {
                let (some, full) = match resource {
                    PressureResource::Cpu => ("system.cpu.linux.pressure.some_time", None),
                    PressureResource::Memory => ("system.memory.linux.pressure.some_time", Some("system.memory.linux.pressure.full_time")),
                    PressureResource::Io => ("system.io.linux.pressure.some_time", Some("system.io.linux.pressure.full_time")),
                };
                [Some((some, pressure.some)), full.zip(pressure.full)].into_iter().flatten()
            });
            let stalled = pressure.map(move |(name, stall)| series(name, "s").reading(Value::AsDouble(stall.total.as_secs_f64()), Instrument::Counter));
            core::iter::once(cpus).chain(memory).chain(stalled).flatten()
        })
    }
}

#[expect(clippy::cast_precision_loss, reason = "OTLP holds a fraction as a double")]
fn ratio(bytes: u64, total: u64) -> Value { Value::AsDouble(bytes as f64 / total as f64) }
