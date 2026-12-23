use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::{Instrument, Series, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{Keyspace, ServerSample};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let ratio = self.hits.zip(self.misses).and_then(|(hits, misses)| {
                #[expect(clippy::cast_precision_loss, reason = "Ratios are floating point")]
                let (hits, misses) = (hits as f64, misses as f64);
                (hits + misses > 0.0).then_some(Value::AsDouble(hits / (hits + misses)))
            });
            let age = self.last_save.filter(|last| *last <= self.time).map(|last| Value::AsDouble(self.time.duration_since(last).unsigned_abs().as_secs_f64()));
            let readings = [
                ("redis.uptime", "s", self.uptime.map(number), Instrument::Gauge),
                ("redis.clients.connected", "{client}", self.clients.map(number), Instrument::Gauge),
                ("redis.clients.blocked", "{client}", self.blocked_clients.map(number), Instrument::Gauge),
                ("redis.clients.limit", "{client}", self.max_clients.map(number), Instrument::Gauge),
                ("redis.memory.used", "By", self.used_memory.map(number), Instrument::Gauge),
                ("redis.memory.rss", "By", self.resident_memory.map(number), Instrument::Gauge),
                ("redis.memory.fragmentation", "1", self.fragmentation.map(Value::AsDouble), Instrument::Gauge),
                ("redis.commands.processed", "{command}", self.commands.map(number), Instrument::Counter),
                ("redis.clients.rejected", "{connection}", self.rejected.map(number), Instrument::Counter),
                ("redis.keys.evicted", "{key}", self.evicted.map(number), Instrument::Counter),
                ("redis.keys.expired", "{key}", self.expired.map(number), Instrument::Counter),
                ("redis.keyspace.hits", "{operation}", self.hits.map(number), Instrument::Counter),
                ("redis.keyspace.misses", "{operation}", self.misses.map(number), Instrument::Counter),
                ("redis.network.received", "By", self.received.map(number), Instrument::Counter),
                ("redis.network.transmitted", "By", self.transmitted.map(number), Instrument::Counter),
                ("redis.replication.connected_replicas", "{replica}", self.replicas.map(number), Instrument::Gauge),
                ("redis.replication.last_primary_io", "s", self.last_primary_io.map(number), Instrument::Gauge),
                ("redis.persistence.rdb.unsaved_changes", "{change}", self.changes.map(number), Instrument::Gauge),
                ("redis.persistence.aof.size", "By", self.append_only_bytes.map(number), Instrument::Gauge),
                ("redis.memory.limit", "By", self.max_memory.filter(|&limit| limit > 0).map(number), Instrument::Gauge),
                ("redis.keyspace.hit_ratio", "1", ratio, Instrument::Gauge),
                ("redis.persistence.rdb.last_save_age", "s", age, Instrument::Gauge),
                ("redis.persistence.rdb.last_save_ok", "1", self.rdb_save_ok.map(|ok| Value::AsInt(i64::from(ok))), Instrument::Gauge),
                ("redis.persistence.aof.enabled", "1", self.aof_enabled.map(|on| Value::AsInt(i64::from(on))), Instrument::Gauge),
                ("redis.persistence.aof.last_write_ok", "1", self.aof_write_ok.map(|ok| Value::AsInt(i64::from(ok))), Instrument::Gauge),
                ("redis.replication.primary_link_up", "1", self.primary_link_up.map(|up| Value::AsInt(i64::from(up))), Instrument::Gauge),
            ]
            .into_iter()
            .filter_map(move |(name, unit, value, instrument)| Series { time, start: 0, name, unit }.reading(value?, instrument));
            let spaces: [(_, _, fn(&Keyspace) -> Option<u64>); 3] = [
                ("redis.keyspace.keys", "{key}", |space: &Keyspace| space.keys),
                ("redis.keyspace.expiring_keys", "{key}", |space: &Keyspace| space.expires),
                ("redis.keyspace.average_ttl", "ms", |space: &Keyspace| space.average_ttl_ms),
            ];
            readings.chain(spaces.into_iter().filter_map(move |(name, unit, observe)| {
                let series = Series { time, start: 0, name, unit };
                series.metric(self.databases.iter().filter_map(|(id, space)| Some(series.point(number(observe(space)?), [KeyValue::new(DB_NAMESPACE, id.to_string())]))).collect(), Instrument::Gauge)
            }))
        })
    }
}
