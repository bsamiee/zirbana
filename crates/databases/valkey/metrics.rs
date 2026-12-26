use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use crate::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

const READINGS: &[(&str, &str, Instrument, &str)] = &[
    ("redis.clients.connected", "{client}", UpDownCounter, "connected_clients"),
    ("redis.clients.blocked", "{client}", UpDownCounter, "blocked_clients"),
    ("redis.clients.limit", "{client}", Gauge, "maxclients"),
    ("redis.connections.rejected", "{connection}", Counter, "rejected_connections"),
    ("redis.memory.used", "By", Gauge, "used_memory"),
    ("redis.maxmemory", "By", Gauge, "maxmemory"),
    ("redis.commands.processed", "{command}", Counter, "total_commands_processed"),
    ("redis.errors", "{error}", Counter, "total_error_replies"),
    ("redis.keys.evicted", "{key}", Counter, "evicted_keys"),
    ("redis.keys.expired", "{event}", Counter, "expired_keys"),
    ("redis.keyspace.hits", "{hit}", Counter, "keyspace_hits"),
    ("redis.keyspace.misses", "{miss}", Counter, "keyspace_misses"),
    ("redis.slaves.connected", "{replica}", UpDownCounter, "connected_slaves"),
    ("redis.replication.primary_link_up", "1", Gauge, "master_link_status"),
    ("redis.rdb.last_save_ok", "1", Gauge, "rdb_last_bgsave_status"),
    ("redis.aof.size", "By", Gauge, "aof_current_size"),
    ("redis.aof.last_write_ok", "1", Gauge, "aof_last_write_status"),
    ("redis.aof.last_rewrite_ok", "1", Gauge, "aof_last_bgrewrite_status"),
    ("redis.aof.fsync.delayed", "{fsync}", Counter, "aof_delayed_fsync"),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let value = |field: &str| match self.info.get(field)?.as_str() {
            "ok" | "up" => Some(1),
            "err" | "down" => Some(0),
            text => text.parse::<u64>().ok(),
        };
        let started = value("uptime_in_seconds").and_then(|uptime| Timestamp::from_second(self.time.as_second().checked_sub_unsigned(uptime)?).ok());
        let series = |name, unit, instrument| Series { time: self.time, start: started.filter(|_| instrument == Counter), name, unit, instrument };
        let server = READINGS.iter().filter_map(|&(name, unit, instrument, field)| Some(series(name, unit, instrument).point(number(value(field)?), [])));
        let keys = series("redis.db.keys", "{key}", Gauge);
        let databases = self.databases.iter().filter_map(|(id, database)| Some(keys.point(number(*database.get("keys")?), [KeyValue::new(DB_NAMESPACE, id.to_string())])));
        metrics(server.chain(databases)).into_iter()
    }
}
