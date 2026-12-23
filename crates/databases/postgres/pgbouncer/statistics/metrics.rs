use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_proto::tonic::metrics::v1::{Metric, NumberDataPoint};
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{Pool, PoolerSample};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let clients = Series { time, start: 0, name: "pgbouncer.clients", unit: "{connection}" };
            let servers = Series { time, start: 0, name: "pgbouncer.servers", unit: "{connection}" };
            let wait = Series { time, start: 0, name: "pgbouncer.queue.oldest_wait", unit: "s" };
            [
                clients.metric(self.entries.iter().flat_map(|pool| pool.connections(clients, ["active", "waiting"], pool.clients)).collect(), Instrument::Gauge),
                servers.metric(self.entries.iter().flat_map(|pool| pool.connections(servers, ["active", "idle", "used", "login"], pool.servers)).collect(), Instrument::Gauge),
                wait.metric(self.entries.iter().map(|pool| wait.point(Value::AsDouble(pool.oldest_wait.as_secs_f64()), pool.labels())).collect(), Instrument::Gauge),
            ]
            .into_iter()
            .flatten()
        })
    }
}

impl Pool {
    fn labels(&self) -> impl Iterator<Item = KeyValue> + use<> {
        [KeyValue::new(DB_NAMESPACE, self.database.clone()), KeyValue::new("pgbouncer.user", self.user.clone())]
            .into_iter()
            .chain(self.mode.clone().map(|mode| KeyValue::new("pgbouncer.pool.mode", mode)))
    }

    fn connections<const COUNT: usize>(&self, series: Series, states: [&'static str; COUNT], counts: [u64; COUNT]) -> impl Iterator<Item = NumberDataPoint> {
        states.into_iter().zip(counts).map(move |(state, count)| series.point(number(count), self.labels().chain([KeyValue::new("pgbouncer.connection.state", state)])))
    }
}
