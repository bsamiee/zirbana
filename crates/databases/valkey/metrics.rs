use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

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

const STATES: [(&str, &str, &str, &str, [&str; 2]); 3] = [
    ("redis.replication.primary_link.status", "{link}", "master_link_status", "redis.replication.primary_link.state", ["up", "down"]),
    ("redis.rdb.last_save.status", "{save}", "rdb_last_bgsave_status", "redis.rdb.last_save.state", ["ok", "err"]),
    ("redis.aof.last_write.status", "{write}", "aof_last_write_status", "redis.aof.last_write.state", ["ok", "err"]),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let started = self.get::<i64>("uptime_in_seconds").and_then(|uptime| Timestamp::from_second(self.time.as_second() - uptime).ok());
        let series = |name, unit, instrument| Series { time: self.time, start: started.filter(|_| instrument == Counter), name, unit, instrument };
        let readings = READINGS.iter().filter_map(|&(name, unit, instrument, field)| Some(series(name, unit, instrument).point(number(self.get(field)?), [])));
        let states = STATES.iter().filter_map(|(name, unit, field, key, known)| Some(series(name, unit, UpDownCounter).states(key, known, [self.info.get(*field)?.as_str()])));
        let fragmentation = self.get::<f64>("mem_fragmentation_ratio").filter(|ratio| ratio.is_finite());
        let saved = self.get("rdb_last_save_time").and_then(|time| Timestamp::from_second(time).ok()).map(|at| self.time.duration_since(at).as_secs_f64());
        let ratios = [("redis.memory.fragmentation_ratio", "1", fragmentation), ("redis.rdb.last_save.age", "s", saved)];
        let ratios = ratios.into_iter().filter_map(|(name, unit, value)| Some(series(name, unit, Gauge).point(Value::AsDouble(value?), [])));
        let databases = self.databases.iter().flat_map(|(id, space)| {
            [("redis.db.keys", "{key}", "keys"), ("redis.db.expires", "{key}", "expires"), ("redis.db.avg_ttl", "ms", "avg_ttl")]
                .map(|(name, unit, field)| Some(series(name, unit, Gauge).point(number(*space.get(field)?), [KeyValue::new(DB_NAMESPACE, id.to_string())])))
        });
        metrics(readings.chain(states.flatten()).chain(ratios).chain(databases.flatten())).into_iter()
    }
}
