use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, metrics, number};

use crate::statistics::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

const READINGS: [(&str, &str, Instrument, &str); 31] = [
    ("redis.uptime", "s", Counter, "uptime_in_seconds"),
    ("redis.loading", "1", Gauge, "loading"),
    ("redis.clients.connected", "{client}", UpDownCounter, "connected_clients"),
    ("redis.clients.blocked", "{client}", UpDownCounter, "blocked_clients"),
    ("redis.clients.limit", "{client}", Gauge, "maxclients"),
    ("redis.connections.received", "{connection}", Counter, "total_connections_received"),
    ("redis.connections.rejected", "{connection}", Counter, "rejected_connections"),
    ("redis.memory.used", "By", Gauge, "used_memory"),
    ("redis.memory.rss", "By", Gauge, "used_memory_rss"),
    ("redis.memory.fragmentation_ratio", "1", Gauge, "mem_fragmentation_ratio"),
    ("redis.maxmemory", "By", Gauge, "maxmemory"),
    ("redis.memory.limit_exceeded.time", "ms", Counter, "total_eviction_exceeded_time"),
    ("redis.commands.processed", "{command}", Counter, "total_commands_processed"),
    ("redis.errors", "{error}", Counter, "total_error_replies"),
    ("redis.keys.evicted", "{key}", Counter, "evicted_keys"),
    ("redis.keys.expired", "{event}", Counter, "expired_keys"),
    ("redis.keyspace.hits", "{hit}", Counter, "keyspace_hits"),
    ("redis.keyspace.misses", "{miss}", Counter, "keyspace_misses"),
    ("redis.net.input", "By", Counter, "total_net_input_bytes"),
    ("redis.net.output", "By", Counter, "total_net_output_bytes"),
    ("redis.latest_fork", "us", Gauge, "latest_fork_usec"),
    ("redis.slaves.connected", "{replica}", UpDownCounter, "connected_slaves"),
    ("redis.replication.last_primary_io.age", "s", Gauge, "master_last_io_seconds_ago"),
    ("redis.replication.primary_link_up", "1", Gauge, "master_link_status"),
    ("redis.rdb.changes_since_last_save", "{change}", UpDownCounter, "rdb_changes_since_last_save"),
    ("redis.rdb.last_save_ok", "1", Gauge, "rdb_last_bgsave_status"),
    ("redis.aof.enabled", "1", Gauge, "aof_enabled"),
    ("redis.aof.size", "By", Gauge, "aof_current_size"),
    ("redis.aof.last_write_ok", "1", Gauge, "aof_last_write_status"),
    ("redis.aof.last_rewrite_ok", "1", Gauge, "aof_last_bgrewrite_status"),
    ("redis.aof.fsync.delayed", "{fsync}", Counter, "aof_delayed_fsync"),
];

const FAMILIES: [(&str, &str, &str, &str); 2] = [("redis.cpu.time", "s", "state", "used_cpu_"), ("redis.acl.denials", "{denial}", "reason", "acl_access_denied_")];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        let started = self.get::<i64>("uptime_in_seconds").and_then(|uptime| Timestamp::from_second(self.time.as_second() - uptime).ok());
        let series = |name, unit, instrument| Series { time: self.time, start: started.filter(|_| instrument == Counter), name, unit, instrument };
        let has_saved = self.get::<u64>("rdb_saves").is_some_and(|saves| saves > 0);
        let server = READINGS
            .iter()
            .filter(|(.., field)| has_saved || !field.starts_with("rdb_"))
            .filter_map(|&(name, unit, instrument, field)| Some(series(name, unit, instrument).point(measured(self.info.get(field)?)?, [])));
        let saved = self.get("rdb_last_save_time").filter(|_| has_saved).and_then(|time| Timestamp::from_second(time).ok());
        let age = saved.map(|at| series("redis.rdb.last_save.age", "s", Gauge).point(Value::AsDouble(self.time.duration_since(at).as_secs_f64()), []));
        let families = FAMILIES.iter().flat_map(|&(name, unit, attribute, prefix)| {
            let fields = self.info.iter().filter_map(move |(field, text)| Some((field.strip_prefix(prefix)?, measured(text)?)));
            fields.map(move |(part, value)| series(name, unit, Counter).point(value, [KeyValue::new(attribute, part.to_owned())]))
        });
        let databases = self.databases.iter().flat_map(|(id, space)| {
            [("redis.db.keys", "{key}", "keys"), ("redis.db.expires", "{key}", "expires"), ("redis.db.avg_ttl", "ms", "avg_ttl")]
                .map(|(name, unit, field)| Some(series(name, unit, Gauge).point(number(*space.get(field)?), [KeyValue::new(DB_NAMESPACE, id.to_string())])))
        });
        metrics(server.chain(age).chain(families).chain(databases.flatten())).into_iter()
    }
}

fn measured(text: &str) -> Option<Value> {
    match text {
        "ok" | "up" => Some(number(1)),
        "err" | "down" => Some(number(0)),
        _ => text.parse().map(number).ok().or_else(|| text.parse().ok().filter(|value: &f64| value.is_finite() && value.is_sign_positive()).map(Value::AsDouble)),
    }
}
