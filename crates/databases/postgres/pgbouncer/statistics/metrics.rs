use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{DB_CLIENT_CONNECTION_POOL_NAME, DB_CLIENT_CONNECTION_STATE, DB_NAMESPACE};
use opentelemetry_semantic_conventions::metric::{DB_CLIENT_CONNECTION_COUNT, DB_CLIENT_CONNECTION_PENDING_REQUESTS};
use zirbana_telemetry::metrics::Instrument::{Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{Pool, PoolerSample};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl PoolerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let metric = |name, unit, instrument, read: fn(&Pool) -> Value| {
                let series = Series { time, start: 0, name, unit };
                series.metric(self.entries.iter().map(|pool| series.point(read(pool), pool.labels())).collect(), instrument)
            };
            let connections = Series { time, start: 0, name: DB_CLIENT_CONNECTION_COUNT, unit: "{connection}" };
            let states = self.entries.iter().flat_map(|pool| {
                let [active, idle, unchecked, login] = pool.servers;
                [("used", active + login), ("idle", idle + unchecked)]
                    .map(|(state, count)| connections.point(number(count), pool.labels().into_iter().chain([KeyValue::new(DB_CLIENT_CONNECTION_STATE, state)])))
            });
            [
                connections.metric(states.collect(), UpDownCounter),
                metric(DB_CLIENT_CONNECTION_PENDING_REQUESTS, "{request}", UpDownCounter, |pool| number(pool.clients[1])),
                metric("pgbouncer.client.active", "{client}", UpDownCounter, |pool| number(pool.clients[0])),
                metric("pgbouncer.client.max_wait_duration", "s", Gauge, |pool| Value::AsDouble(pool.oldest_wait.as_secs_f64())),
            ]
            .into_iter()
            .flatten()
        })
    }
}

impl Pool {
    fn labels(&self) -> [KeyValue; 2] { [KeyValue::new(DB_CLIENT_CONNECTION_POOL_NAME, format!("{}/{}", self.database, self.user)), KeyValue::new(DB_NAMESPACE, self.database.clone())] }
}
