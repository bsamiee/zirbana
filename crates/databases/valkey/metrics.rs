use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

use crate::statistics::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

const READINGS: [(&str, &str, Instrument, &str); 20] = [
    ("redis.uptime", "s", Counter, "uptime_in_seconds"),
    ("redis.clients.connected", "{client}", UpDownCounter, "connected_clients"),
    ("redis.clients.blocked", "{client}", UpDownCounter, "blocked_clients"),
    ("redis.clients.limit", "{client}", Gauge, "maxclients"),
    ("redis.connections.rejected", "{connection}", Counter, "rejected_connections"),
    ("redis.memory.used", "By", Gauge, "used_memory"),
    ("redis.memory.rss", "By", Gauge, "used_memory_rss"),
    ("redis.maxmemory", "By", Gauge, "maxmemory"),
    ("redis.commands.processed", "{command}", Counter, "total_commands_processed"),
    ("redis.keys.evicted", "{key}", Counter, "evicted_keys"),
    ("redis.keys.expired", "{event}", Counter, "expired_keys"),
    ("redis.keyspace.hits", "{hit}", Counter, "keyspace_hits"),
    ("redis.keyspace.misses", "{miss}", Counter, "keyspace_misses"),
    ("redis.net.input", "By", Counter, "total_net_input_bytes"),
    ("redis.net.output", "By", Counter, "total_net_output_bytes"),
    ("redis.slaves.connected", "{replica}", UpDownCounter, "connected_slaves"),
    ("redis.replication.last_primary_io.age", "s", Gauge, "master_last_io_seconds_ago"),
    ("redis.rdb.changes_since_last_save", "{change}", UpDownCounter, "rdb_changes_since_last_save"),
    ("redis.aof.enabled", "1", Gauge, "aof_enabled"),
    ("redis.aof.size", "By", Gauge, "aof_current_size"),
];

const FLAGS: [(&str, &str, &str); 3] =
    [("redis.replication.primary_link_up", "master_link_status", "up"), ("redis.rdb.last_save_ok", "rdb_last_bgsave_status", "ok"), ("redis.aof.last_write_ok", "aof_last_write_status", "ok")];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let started = self.get::<i64>("uptime_in_seconds").and_then(|uptime| Timestamp::from_second(self.time.as_second() - uptime).ok());
        let series = |name, unit| Series { time: self.time, start: None, name, unit };
        let readings = READINGS.into_iter().map(|(name, unit, instrument, field)| (name, unit, instrument, self.get::<u64>(field).map(number)));
        let flags = FLAGS.into_iter().map(|(name, field, on)| (name, "1", Gauge, self.info.get(field).map(|state| number(u64::from(state == on)))));
        let fragmentation = self.get::<f64>("mem_fragmentation_ratio").filter(|ratio| ratio.is_finite());
        let saved = self.get("rdb_last_save_time").and_then(|time| Timestamp::from_second(time).ok()).map(|at| self.time.duration_since(at).as_secs_f64());
        let ratios = [("redis.memory.fragmentation_ratio", "1", fragmentation), ("redis.rdb.last_save.age", "s", saved)].map(|(name, unit, value)| (name, unit, Gauge, value.map(Value::AsDouble)));
        let server = readings
            .chain(flags)
            .chain(ratios)
            .filter_map(move |(name, unit, instrument, value)| Series { start: started.filter(|_| instrument == Counter), ..series(name, unit) }.reading(value?, instrument));
        let databases = [("redis.db.keys", "{key}", "keys"), ("redis.db.expires", "{key}", "expires"), ("redis.db.avg_ttl", "ms", "avg_ttl")].into_iter().filter_map(move |(name, unit, field)| {
            let points = self.databases.iter().filter_map(|(id, space)| Some(series(name, unit).point(number(*space.get(field)?), [KeyValue::new("db", id.to_string())])));
            series(name, unit).metric(points.collect(), Gauge)
        });
        server.chain(databases)
    }
}
