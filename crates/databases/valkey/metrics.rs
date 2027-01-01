use jiff::Timestamp;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use zirbana_telemetry::metrics::Instrument::{self, Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{metrics, with_attributes};

use crate::ServerSample;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> Vec<Metric> {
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
        let reading = |field: &str| self.info.get(field)?.number();
        let started = reading("uptime_in_seconds").and_then(|uptime| Timestamp::from_second(self.time.as_second().checked_sub_unsigned(uptime)?).ok());
        let server = READINGS.iter().map(|&(name, unit, instrument, field)| instrument.integer(name, unit, reading(field)));
        let databases = self.databases.iter().flat_map(|(id, counts)| with_attributes([(DB_NAMESPACE, id.to_string())], [Gauge.integer("redis.db.keys", "{key}", counts.get("keys").copied())]));
        metrics(self.time, started, server.chain(databases))
    }
}
