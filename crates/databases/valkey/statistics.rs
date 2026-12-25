use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;

use bytesize::ByteSize;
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
        let limit = self.get::<NonZero<u64>>("maxmemory").map_or_else(String::new, |limit| format!(" of {}", ByteSize(limit.get())));
        writeln!(out, "  Redis-compatible server {version} ({}) at {}", field("role"), self.time)?;
        writeln!(
            out,
            "  Clients {} · blocked {} · memory {}{limit} · evicted {} keys",
            field("connected_clients"),
            field("blocked_clients"),
            self.get("used_memory").map_or_else(|| "unknown".to_owned(), |bytes| ByteSize(bytes).to_string()),
            field("evicted_keys")
        )?;
        self.troubles().try_for_each(|(name, value)| writeln!(out, "  {name} is {value}"))?;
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

    #[must_use]
    pub fn get<T: FromStr>(&self, field: &str) -> Option<T> { self.info.get(field)?.parse().ok() }

    pub fn troubles(&self) -> impl Iterator<Item = (&str, &str)> {
        self.info.iter().map(|(name, value)| (name.as_str(), value.as_str())).filter(|held| match held {
            (_, "err" | "down") | ("loading" | "async_loading", "1") => true,
            ("current_eviction_exceeded_time", milliseconds) => *milliseconds != "0",
            _ => false,
        })
    }
}
