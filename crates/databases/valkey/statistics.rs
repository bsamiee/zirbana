use core::fmt;
use core::str::FromStr;
use std::collections::BTreeMap;

use jiff::Timestamp;
use redis::aio::ConnectionLike;
use redis::{RedisError, cmd};
use serde::Serialize;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "opentelemetry")]
mod metrics;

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
                let count = |name| read(&values, name);
                let expires = count("expires");
                Some((database, Keyspace { keys: count("keys"), expires, average_ttl_ms: count("avg_ttl").filter(|_| expires != Some(0)) }))
            })
            .collect();
        Self {
            time: read(&fields, "server_time_usec").filter(|&time| time > 0).and_then(|time| Timestamp::from_microsecond(time).ok()).unwrap_or(received),
            version: get("valkey_version").or_else(|| get("redis_version")).map(str::to_owned),
            role: get("role").map(str::to_owned),
            uptime: read(&fields, "uptime_in_seconds"),
            clients: read(&fields, "connected_clients"),
            blocked_clients: read(&fields, "blocked_clients"),
            max_clients: read(&fields, "maxclients"),
            used_memory: read(&fields, "used_memory"),
            resident_memory: read(&fields, "used_memory_rss"),
            fragmentation: read::<f64>(&fields, "mem_fragmentation_ratio").filter(|value| value.is_finite()),
            commands: read(&fields, "total_commands_processed"),
            rejected: read(&fields, "rejected_connections"),
            evicted: read(&fields, "evicted_keys"),
            expired: read(&fields, "expired_keys"),
            hits: read(&fields, "keyspace_hits"),
            misses: read(&fields, "keyspace_misses"),
            received: read(&fields, "total_net_input_bytes"),
            transmitted: read(&fields, "total_net_output_bytes"),
            replicas: read(&fields, "connected_slaves"),
            last_primary_io: read(&fields, "master_last_io_seconds_ago"),
            changes: read(&fields, "rdb_changes_since_last_save"),
            append_only_bytes: read(&fields, "aof_current_size"),
            max_memory: read(&fields, "maxmemory"),
            last_save: read(&fields, "rdb_last_save_time").and_then(|time| Timestamp::from_second(time).ok()),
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
}

fn read<T: FromStr>(fields: &BTreeMap<&str, &str>, name: &str) -> Option<T> { fields.get(name)?.parse().ok() }
