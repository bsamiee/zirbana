use jiff::Timestamp;
use oci_spec::image::Os;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::metric::{SYSTEM_CPU_LOGICAL_COUNT, SYSTEM_MEMORY_LIMIT, SYSTEM_MEMORY_LINUX_AVAILABLE};
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::unix_nanos;

use crate::facts::{Host, PressureResource};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub fn metrics(&self, observed: Timestamp) -> impl Iterator<Item = Metric> {
        unix_nanos(observed).into_iter().flat_map(move |time| {
            let series = move |name, unit| Series { time, start: 0, name, unit };
            let memory = self.memory.0.as_ref().ok();
            let capacity = [
                (SYSTEM_CPU_LOGICAL_COUNT, "{cpu}", self.cpus.0.as_ref().ok().map(|count| count.get().into())),
                (SYSTEM_MEMORY_LIMIT, "By", memory.map(|memory| memory.total.get())),
                (SYSTEM_MEMORY_LINUX_AVAILABLE, "By", memory.filter(|_| self.operating_system == Os::Linux).and_then(|memory| memory.available)),
            ]
            .into_iter()
            .filter_map(move |(name, unit, amount)| series(name, unit).reading(number(amount?), Instrument::UpDownCounter));
            let pressure = self.pressure.iter().filter_map(|(resource, pressure)| Some((resource, pressure.0.as_ref().ok()?))).flat_map(|(resource, pressure)| {
                let (some, full) = match resource {
                    PressureResource::Cpu => ("system.cpu.linux.pressure.some_time", None),
                    PressureResource::Memory => ("system.memory.linux.pressure.some_time", Some("system.memory.linux.pressure.full_time")),
                    PressureResource::Io => ("system.io.linux.pressure.some_time", Some("system.io.linux.pressure.full_time")),
                };
                [Some((some, pressure.some)), full.zip(pressure.full)].into_iter().flatten()
            });
            capacity.chain(pressure.filter_map(move |(name, stall)| series(name, "s").reading(Value::AsDouble(stall.total.as_secs_f64()), Instrument::Counter)))
        })
    }
}
