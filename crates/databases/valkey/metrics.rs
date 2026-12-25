use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};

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
        let series = move |name, unit, instrument: Instrument| Series { time: self.time, start: started.filter(|_| instrument == Counter), name, unit };
        let has_saved = self.get::<u64>("rdb_saves").is_some_and(|saves| saves > 0);
        let server = READINGS
            .into_iter()
            .filter(move |(.., field)| has_saved || !field.starts_with("rdb_"))
            .filter_map(move |(name, unit, instrument, field)| series(name, unit, instrument).reading(measured(self.info.get(field)?)?, instrument));
        let saved = self.get("rdb_last_save_time").filter(|_| has_saved).and_then(|time| Timestamp::from_second(time).ok());
        let age = saved.and_then(|at| series("redis.rdb.last_save.age", "s", Gauge).reading(Value::AsDouble(self.time.duration_since(at).as_secs_f64()), Gauge));
        let families = FAMILIES.into_iter().filter_map(move |(name, unit, attribute, prefix)| {
            let series = series(name, unit, Counter);
            let points = self.info.iter().filter_map(|(field, text)| Some(series.point(measured(text)?, [KeyValue::new(attribute, field.strip_prefix(prefix)?.to_owned())])));
            series.metric(points.collect(), Counter)
        });
        let databases = [("redis.db.keys", "{key}", "keys"), ("redis.db.expires", "{key}", "expires"), ("redis.db.avg_ttl", "ms", "avg_ttl")].into_iter().filter_map(move |(name, unit, field)| {
            let series = series(name, unit, Gauge);
            let points = self.databases.iter().filter_map(|(id, space)| Some(series.point(number(*space.get(field)?), [KeyValue::new("db", id.to_string())])));
            series.metric(points.collect(), Gauge)
        });
        server.chain(age).chain(families).chain(databases)
    }
}

fn measured(text: &str) -> Option<Value> {
    match text {
        "ok" | "up" => Some(number(1)),
        "err" | "down" => Some(number(0)),
        _ => text.parse().map(number).ok().or_else(|| text.parse().ok().filter(|value: &f64| value.is_finite() && value.is_sign_positive()).map(Value::AsDouble)),
    }
}
