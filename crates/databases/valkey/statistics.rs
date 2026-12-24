use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use redis::aio::ConnectionLike;
use redis::{InfoDict, RedisError, Value, cmd};
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ServerSample {
    pub time: Timestamp,
    pub version: Option<String>,
    pub role: Option<String>,
    pub uptime: Option<u64>,
    pub clients: Option<u64>,
    pub blocked_clients: Option<u64>,
    pub max_clients: Option<u64>,
    pub used_memory: Option<u64>,
    pub resident_memory: Option<u64>,
    pub fragmentation: Option<f64>,
    pub commands: Option<u64>,
    pub rejected: Option<u64>,
    pub evicted: Option<u64>,
    pub expired: Option<u64>,
    pub hits: Option<u64>,
    pub misses: Option<u64>,
    pub received: Option<u64>,
    pub transmitted: Option<u64>,
    pub replicas: Option<u64>,
    pub last_primary_io: Option<u64>,
    pub changes: Option<u64>,
    pub append_only_bytes: Option<u64>,
    pub max_memory: Option<u64>,
    pub last_save: Option<Timestamp>,
    pub rdb_save_ok: Option<bool>,
    pub aof_enabled: Option<bool>,
    pub aof_write_ok: Option<bool>,
    pub primary_link_up: Option<bool>,
    pub databases: BTreeMap<u32, Keyspace>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Keyspace {
    pub keys: Option<u64>,
    pub expires: Option<u64>,
    pub average_ttl_ms: Option<u64>,
}

impl fmt::Display for ServerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = |value: Option<u64>| {
            fmt::from_fn(move |formatter| match value {
                Some(value) => write!(formatter, "{value}"),
                None => formatter.write_str("unknown"),
            })
        };
        writeln!(out, "  Redis-compatible server {} ({}) at {}", self.version.as_deref().unwrap_or("unknown version"), self.role.as_deref().unwrap_or("unknown role"), self.time)?;
        writeln!(out, "  Clients {} · blocked {} · memory {} B", value(self.clients), value(self.blocked_clients), value(self.used_memory))?;
        self.databases.iter().try_for_each(|(id, space)| writeln!(out, "  Database {id} · {} keys, {} with expiry", value(space.keys), value(space.expires)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    pub async fn observe(connection: &mut impl ConnectionLike) -> Result<Self, RedisError> {
        let info = cmd("INFO").arg("ALL").query_async::<InfoDict>(connection).await?;
        Ok(Self::sample(&info, Timestamp::now()))
    }

    #[must_use]
    pub fn from_info(info: &str, received: Timestamp) -> Self { Self::sample(&InfoDict::new(info), received) }

    fn sample(fields: &InfoDict, received: Timestamp) -> Self {
        let status = |field, expected: &str, other: &str| match fields.get::<String>(field).as_deref() {
            Some(value) if value == expected => Some(true),
            Some(value) if value == other => Some(false),
            _ => None,
        };
        let databases = fields
            .iter()
            .filter_map(|(key, text)| {
                let Value::SimpleString(text) = text else { return None };
                let digits = key.strip_prefix("db")?;
                let database = digits.bytes().all(|byte| byte.is_ascii_digit()).then(|| digits.parse().ok()).flatten()?;
                let values = text.split(',').filter_map(|field| field.split_once('=')).collect::<BTreeMap<_, _>>();
                let count = |name| values.get(name)?.parse().ok();
                Some((database, Keyspace { keys: count("keys"), expires: count("expires"), average_ttl_ms: count("avg_ttl") }))
            })
            .collect();
        Self {
            time: fields.get("server_time_usec").filter(|&time| time > 0).and_then(|time| Timestamp::from_microsecond(time).ok()).unwrap_or(received),
            version: fields.get("valkey_version").or_else(|| fields.get("redis_version")),
            role: fields.get("role"),
            uptime: fields.get("uptime_in_seconds"),
            clients: fields.get("connected_clients"),
            blocked_clients: fields.get("blocked_clients"),
            max_clients: fields.get("maxclients"),
            used_memory: fields.get("used_memory"),
            resident_memory: fields.get("used_memory_rss"),
            fragmentation: fields.get::<f64>("mem_fragmentation_ratio").filter(|value| value.is_finite()),
            commands: fields.get("total_commands_processed"),
            rejected: fields.get("rejected_connections"),
            evicted: fields.get("evicted_keys"),
            expired: fields.get("expired_keys"),
            hits: fields.get("keyspace_hits"),
            misses: fields.get("keyspace_misses"),
            received: fields.get("total_net_input_bytes"),
            transmitted: fields.get("total_net_output_bytes"),
            replicas: fields.get("connected_slaves"),
            last_primary_io: fields.get("master_last_io_seconds_ago"),
            changes: fields.get("rdb_changes_since_last_save"),
            append_only_bytes: fields.get("aof_current_size"),
            max_memory: fields.get("maxmemory"),
            last_save: fields.get("rdb_last_save_time").and_then(|time| Timestamp::from_second(time).ok()),
            rdb_save_ok: status("rdb_last_bgsave_status", "ok", "err"),
            aof_enabled: status("aof_enabled", "1", "0"),
            aof_write_ok: status("aof_last_write_status", "ok", "err"),
            primary_link_up: status("master_link_status", "up", "down"),
            databases,
        }
    }
}
