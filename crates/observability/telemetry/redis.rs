use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::DB_NAMESPACE;
use redis::aio::ConnectionLike;
use redis::{RedisError, cmd};
use serde::Serialize;

use crate::measurements::{Series, number};
use crate::otlp::unix_nanos;

macro_rules! readings {
    ($($field:ident: $kind:ty => $source:literal, $metric:literal, $unit:literal, $counter:expr;)+) => {
        #[derive(Debug, Clone, Serialize)]
        struct Readings { $($field: Option<$kind>,)+ }

        impl Readings {
            fn from_info(info: &BTreeMap<&str, &str>) -> Self { Self { $($field: info.get($source).copied().and_then(Reading::parse),)+ } }

            fn metrics(&self, time: u64) -> impl Iterator<Item = Metric> + use<> {
                [$(
                    self.$field.and_then(|value| Series { time, start: 0, name: concat!("redis.", $metric), unit: $unit }.reading(value.point(), $counter)),
                )+].into_iter().flatten()
            }
        }
    };
}

readings! {
    uptime: u64 => "uptime_in_seconds", "uptime", "s", None;
    clients: u64 => "connected_clients", "clients.connected", "{client}", None;
    blocked_clients: u64 => "blocked_clients", "clients.blocked", "{client}", None;
    max_clients: u64 => "maxclients", "clients.limit", "{client}", None;
    used_memory: u64 => "used_memory", "memory.used", "By", None;
    resident_memory: u64 => "used_memory_rss", "memory.rss", "By", None;
    fragmentation: f64 => "mem_fragmentation_ratio", "memory.fragmentation", "1", None;
    commands: u64 => "total_commands_processed", "commands.processed", "{command}", Some(true);
    rejected: u64 => "rejected_connections", "clients.rejected", "{connection}", Some(true);
    evicted: u64 => "evicted_keys", "keys.evicted", "{key}", Some(true);
    expired: u64 => "expired_keys", "keys.expired", "{key}", Some(true);
    hits: u64 => "keyspace_hits", "keyspace.hits", "{operation}", Some(true);
    misses: u64 => "keyspace_misses", "keyspace.misses", "{operation}", Some(true);
    received: u64 => "total_net_input_bytes", "network.received", "By", Some(true);
    transmitted: u64 => "total_net_output_bytes", "network.transmitted", "By", Some(true);
    replicas: u64 => "connected_slaves", "replication.connected_replicas", "{replica}", None;
    last_primary_io: u64 => "master_last_io_seconds_ago", "replication.last_primary_io", "s", None;
    changes: u64 => "rdb_changes_since_last_save", "persistence.rdb.unsaved_changes", "{change}", None;
    append_only_bytes: u64 => "aof_current_size", "persistence.aof.size", "By", None;
}

trait Reading: Sized {
    fn parse(text: &str) -> Option<Self>;
    fn point(self) -> Value;
}

impl Reading for u64 {
    fn parse(text: &str) -> Option<Self> { text.parse().ok() }
    fn point(self) -> Value { number(self) }
}

impl Reading for f64 {
    fn parse(text: &str) -> Option<Self> { text.parse::<Self>().ok().filter(|value| value.is_finite()) }
    fn point(self) -> Value { Value::AsDouble(self) }
}

#[derive(Debug, Clone, Serialize)]
pub struct Redis {
    pub time: Timestamp,
    pub version: Option<String>,
    pub role: Option<String>,
    #[serde(flatten)]
    readings: Readings,
    max_memory: Option<u64>,
    last_save: Option<Timestamp>,
    rdb_save_ok: Option<bool>,
    aof_enabled: Option<bool>,
    aof_write_ok: Option<bool>,
    primary_link_up: Option<bool>,
    databases: BTreeMap<u32, Keyspace>,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Keyspace {
    keys: Option<u64>,
    expires: Option<u64>,
    average_ttl_ms: Option<u64>,
}

impl Redis {
    pub async fn observe(connection: &mut impl ConnectionLike) -> Result<Self, RedisError> {
        let info = cmd("INFO").arg("ALL").query_async::<String>(connection).await?;
        Ok(Self::from_info(&info, Timestamp::now()))
    }

    #[must_use]
    pub fn from_info(info: &str, received: Timestamp) -> Self {
        let fields = info.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.split_once(':')).collect::<BTreeMap<_, _>>();
        let get = |field| fields.get(field).copied();
        let status = |field, expected: &str, other: &str| match get(field) {
            Some(value) if value == expected => Some(true),
            Some(value) if value == other => Some(false),
            _ => None,
        };
        let databases = fields
            .iter()
            .filter_map(|(key, text)| {
                let digits = key.strip_prefix("db")?;
                let database = digits.bytes().all(|byte| byte.is_ascii_digit()).then(|| digits.parse().ok()).flatten()?;
                let values = text.split(',').filter_map(|field| field.split_once('=')).collect::<BTreeMap<_, _>>();
                let read = |name| values.get(name).and_then(|value| value.parse().ok());
                let expires = read("expires");
                Some((database, Keyspace { keys: read("keys"), expires, average_ttl_ms: read("avg_ttl").filter(|_| expires != Some(0)) }))
            })
            .collect();
        Self {
            time: get("server_time_usec").and_then(|text| text.parse().ok()).filter(|&time| time > 0).and_then(|time| Timestamp::from_microsecond(time).ok()).unwrap_or(received),
            version: get("valkey_version").or_else(|| get("redis_version")).map(str::to_owned),
            role: get("role").map(str::to_owned),
            readings: Readings::from_info(&fields),
            max_memory: get("maxmemory").and_then(|text| text.parse().ok()),
            last_save: get("rdb_last_save_time").and_then(|text| text.parse().ok()).and_then(|time| Timestamp::from_second(time).ok()),
            rdb_save_ok: status("rdb_last_bgsave_status", "ok", "err"),
            aof_enabled: get("aof_enabled").and_then(|value| match value {
                "0" => Some(false),
                "1" => Some(true),
                _ => None,
            }),
            aof_write_ok: status("aof_last_write_status", "ok", "err"),
            primary_link_up: status("master_link_status", "up", "down"),
            databases,
        }
    }

    pub fn metrics(&self) -> impl Iterator<Item = Metric> {
        unix_nanos(self.time).into_iter().flat_map(move |time| {
            let ratio = self.readings.hits.zip(self.readings.misses).and_then(|(hits, misses)| {
                #[expect(clippy::cast_precision_loss, reason = "Ratios are floating point")]
                let (hits, misses) = (hits as f64, misses as f64);
                (hits + misses > 0.0).then_some(Value::AsDouble(hits / (hits + misses)))
            });
            let age = self.last_save.filter(|last| *last <= self.time).map(|last| Value::AsDouble(self.time.duration_since(last).unsigned_abs().as_secs_f64()));
            let flags = [
                ("redis.memory.limit", "By", self.max_memory.filter(|&limit| limit > 0).map(number)),
                ("redis.keyspace.hit_ratio", "1", ratio),
                ("redis.persistence.rdb.last_save_age", "s", age),
                ("redis.persistence.rdb.last_save_ok", "1", self.rdb_save_ok.map(|ok| Value::AsInt(i64::from(ok)))),
                ("redis.persistence.aof.enabled", "1", self.aof_enabled.map(|on| Value::AsInt(i64::from(on)))),
                ("redis.persistence.aof.last_write_ok", "1", self.aof_write_ok.map(|ok| Value::AsInt(i64::from(ok)))),
                ("redis.replication.primary_link_up", "1", self.primary_link_up.map(|up| Value::AsInt(i64::from(up)))),
            ]
            .into_iter()
            .filter_map(move |(name, unit, value)| Series { time, start: 0, name, unit }.reading(value?, None));
            let spaces: [(_, _, fn(&Keyspace) -> Option<u64>); 3] = [
                ("redis.keyspace.keys", "{key}", |space: &Keyspace| space.keys),
                ("redis.keyspace.expiring_keys", "{key}", |space: &Keyspace| space.expires),
                ("redis.keyspace.average_ttl", "ms", |space: &Keyspace| space.average_ttl_ms),
            ];
            self.readings.metrics(time).chain(flags).chain(spaces.into_iter().filter_map(move |(name, unit, observe)| {
                let series = Series { time, start: 0, name, unit };
                series.metric(self.databases.iter().filter_map(|(id, space)| Some(series.point(number(observe(space)?), [KeyValue::new(DB_NAMESPACE, id.to_string())]))).collect(), None)
            }))
        })
    }
}

impl fmt::Display for Redis {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = |value: Option<u64>| {
            fmt::from_fn(move |formatter| match value {
                Some(value) => write!(formatter, "{value}"),
                None => formatter.write_str("unknown"),
            })
        };
        writeln!(out, "  Redis-compatible server {} ({}) at {}", self.version.as_deref().unwrap_or("unknown version"), self.role.as_deref().unwrap_or("unknown role"), self.time)?;
        writeln!(out, "  Clients {} · blocked {} · memory {} B", value(self.readings.clients), value(self.readings.blocked_clients), value(self.readings.used_memory))?;
        self.databases.iter().try_for_each(|(id, space)| writeln!(out, "  Database {id} · {} keys, {} with expiry", value(space.keys), value(space.expires)))
    }
}
