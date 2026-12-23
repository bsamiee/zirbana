use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use zirbana_telemetry::metrics::Instrument::{Counter, Gauge, UpDownCounter};
use zirbana_telemetry::metrics::{Series, number};
use zirbana_telemetry::signals::unix_nanos;

use super::{Keyspace, ServerSample};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let reading = |name, unit, instrument, value: Option<u64>| Series { time, start: 0, name, unit }.reading(number(value?), instrument);
            let gauge = |name, unit, value: Option<f64>| Series { time, start: 0, name, unit }.reading(Value::AsDouble(value?), Gauge);
            let flag = |name, value: Option<bool>| reading(name, "1", Gauge, value.map(u64::from));
            let database = |name, unit, read: fn(&Keyspace) -> Option<u64>| {
                let series = Series { time, start: 0, name, unit };
                series.metric(self.databases.iter().filter_map(|(id, space)| Some(series.point(number(read(space)?), [KeyValue::new("db", id.to_string())]))).collect(), Gauge)
            };
            [
                reading("redis.uptime", "s", Counter, self.uptime),
                reading("redis.clients.connected", "{client}", UpDownCounter, self.clients),
                reading("redis.clients.blocked", "{client}", UpDownCounter, self.blocked_clients),
                reading("redis.clients.limit", "{client}", UpDownCounter, self.max_clients),
                reading("redis.connections.rejected", "{connection}", Counter, self.rejected),
                reading("redis.memory.used", "By", Gauge, self.used_memory),
                reading("redis.memory.rss", "By", Gauge, self.resident_memory),
                gauge("redis.memory.fragmentation_ratio", "1", self.fragmentation),
                reading("redis.maxmemory", "By", Gauge, self.max_memory),
                reading("redis.commands.processed", "{command}", Counter, self.commands),
                reading("redis.keys.evicted", "{key}", Counter, self.evicted),
                reading("redis.keys.expired", "{event}", Counter, self.expired),
                reading("redis.keyspace.hits", "{hit}", Counter, self.hits),
                reading("redis.keyspace.misses", "{miss}", Counter, self.misses),
                reading("redis.net.input", "By", Counter, self.received),
                reading("redis.net.output", "By", Counter, self.transmitted),
                reading("redis.slaves.connected", "{replica}", UpDownCounter, self.replicas),
                reading("redis.replication.last_primary_io.age", "s", Gauge, self.last_primary_io),
                flag("redis.replication.primary_link_up", self.primary_link_up),
                reading("redis.rdb.changes_since_last_save", "{change}", UpDownCounter, self.changes),
                gauge("redis.rdb.last_save.age", "s", self.last_save.map(|at| self.time.duration_since(at).as_secs_f64())),
                flag("redis.rdb.last_save_ok", self.rdb_save_ok),
                flag("redis.aof.enabled", self.aof_enabled),
                reading("redis.aof.size", "By", Gauge, self.append_only_bytes),
                flag("redis.aof.last_write_ok", self.aof_write_ok),
                database("redis.db.keys", "{key}", |space| space.keys),
                database("redis.db.expires", "{key}", |space| space.expires),
                database("redis.db.avg_ttl", "ms", |space| space.average_ttl_ms),
            ]
            .into_iter()
            .flatten()
        })
    }
}
