use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ServerSample {
    pub time: Timestamp,
    pub info: BTreeMap<String, String>,
    pub databases: BTreeMap<u32, BTreeMap<String, u64>>,
}

impl fmt::Display for ServerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let field = |name| self.info.get(name).map_or("unknown", String::as_str);
        let version = self.info.get("valkey_version").map_or_else(|| field("redis_version"), String::as_str);
        writeln!(out, "  Redis-compatible server {version} ({}) at {}", field("role"), self.time)?;
        writeln!(
            out,
            "  Clients {} · blocked {} · memory {} (maxmemory {}) · evicted {} keys",
            field("connected_clients"),
            field("blocked_clients"),
            field("used_memory_human"),
            field("maxmemory_human"),
            field("evicted_keys")
        )?;
        self.info.iter().filter(|(_, state)| matches!(state.as_str(), "err" | "down")).try_for_each(|(name, state)| writeln!(out, "  {name} is {state}"))?;
        self.databases.iter().try_for_each(|(id, space)| {
            let count = |name| space.get(name).copied().unwrap_or_default();
            writeln!(out, "  Database {id} · {} keys, {} with expiry", count("keys"), count("expires"))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServerSample {
    #[must_use]
    pub fn from_info(reply: &str, received: Timestamp) -> Self {
        let info = reply.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<BTreeMap<_, _>>();
        let counts = |text: &str| text.split(',').filter_map(|field| field.split_once('=')).filter_map(|(name, count)| Some((name.to_owned(), count.parse().ok()?))).collect();
        let databases = info.iter().filter_map(|(name, text)| Some((name.strip_prefix("db")?.parse().ok()?, counts(text)))).collect();
        let time = info.get("server_time_usec").and_then(|time| Timestamp::from_microsecond(time.parse().ok()?).ok()).unwrap_or(received);
        Self { time, info, databases }
    }
}
