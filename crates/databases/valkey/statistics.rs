use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ServerSample {
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub time: Timestamp,
    pub info: BTreeMap<String, String>,
    pub databases: BTreeMap<u32, BTreeMap<String, u64>>,
}

impl ServerSample {
    #[must_use]
    pub fn from_info(reply: &str, received: Timestamp) -> Self {
        let info = reply.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<BTreeMap<_, _>>();
        let time = info.get("server_time_usec").and_then(|time| Timestamp::from_microsecond(time.parse().ok()?).ok()).unwrap_or(received);
        let counts = |text: &str| text.split(',').filter_map(|field| field.split_once('=')).filter_map(|(name, count)| Some((name.to_owned(), count.parse().ok()?))).collect();
        let databases = info.iter().filter_map(|(name, text)| Some((name.strip_prefix("db")?.parse().ok()?, counts(text)))).collect();
        Self { time, info, databases }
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
        self.databases.iter().try_for_each(|(id, database)| {
            let count = |name| database.get(name).copied().unwrap_or_default();
            writeln!(out, "  Database {id} · {} keys, {} with expiry", count("keys"), count("expires"))
        })
    }
}
