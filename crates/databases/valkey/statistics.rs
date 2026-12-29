use core::fmt;
use std::collections::{BTreeMap, HashMap};

use jiff::Timestamp;
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Keyspace {
    pub keys: u64,
    pub expires: u64,
    pub avg_ttl: u64,
    pub hashes_with_expiring_fields: u64,
}

impl Keyspace {
    fn from_info(text: &str) -> Option<Self> {
        let counts = text.split(',').filter_map(|field| field.split_once('=')).filter_map(|(name, count)| Some((name, count.parse().ok()?))).collect::<HashMap<_, _>>();
        let count = |name| counts.get(name).copied();
        Some(Self {
            keys: count("keys")?,
            expires: count("expires")?,
            avg_ttl: count("avg_ttl")?,
            hashes_with_expiring_fields: count("keys_with_volatile_items").or_else(|| count("subexpiry")).unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ServerSample {
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub time: Timestamp,
    pub info: BTreeMap<String, String>,
    pub databases: BTreeMap<u32, Keyspace>,
}

impl ServerSample {
    #[must_use]
    pub fn from_info(reply: &str, received: Timestamp) -> Self {
        let info = reply.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<BTreeMap<_, _>>();
        let time = info.get("server_time_usec").and_then(|time| Timestamp::from_microsecond(time.parse().ok()?).ok()).unwrap_or(received);
        let databases = info.iter().filter_map(|(name, text)| Some((name.strip_prefix("db")?.parse().ok()?, Keyspace::from_info(text)?))).collect();
        Self { time, info, databases }
    }

    #[must_use]
    pub fn keys(&self) -> u64 { self.databases.values().map(|database| database.keys).sum() }

    #[must_use]
    pub fn max_memory(&self) -> Option<u64> { self.reading("maxmemory") }

    pub(crate) fn reading(&self, field: &str) -> Option<u64> {
        match self.info.get(field)?.as_str() {
            "ok" | "up" => Some(1),
            "err" | "down" => Some(0),
            count => count.parse().ok(),
        }
    }
}

impl fmt::Display for ServerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let field = |name| self.info.get(name).map_or("unknown", String::as_str);
        let version = self.info.get("valkey_version").map_or_else(|| field("redis_version"), String::as_str);
        writeln!(out, "  Redis-compatible server {version} ({}) at {}", field("role"), self.time)?;
        let [clients, blocked] = ["connected_clients", "blocked_clients"].map(field);
        let [memory, limit] = ["used_memory_human", "maxmemory_human"].map(field);
        writeln!(out, "  Clients {clients} · blocked {blocked} · memory {memory} (maxmemory {limit}) · evicted {} keys", field("evicted_keys"))?;
        self.info.iter().filter(|(_, state)| matches!(state.as_str(), "err" | "down")).try_for_each(|(name, state)| writeln!(out, "  {name} is {state}"))?;
        self.databases.iter().try_for_each(|(id, Keyspace { keys, expires, .. })| writeln!(out, "  Database {id} · {keys} keys, {expires} with expiry"))
    }
}
