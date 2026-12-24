use core::fmt;
use core::str::FromStr;
use std::collections::BTreeMap;

use jiff::Timestamp;
use redis::aio::ConnectionLike;
use redis::{InfoDict, RedisError, cmd, from_redis_value_ref};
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
        writeln!(out, "  Clients {} · blocked {} · memory {} B", field("connected_clients"), field("blocked_clients"), field("used_memory"))?;
        self.databases.iter().try_for_each(|(id, space)| {
            let count = |name| space.get(name).copied().unwrap_or_default();
            writeln!(out, "  Database {id} · {} keys, {} with expiry", count("keys"), count("expires"))
        })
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

    #[must_use]
    pub fn get<T: FromStr>(&self, field: &str) -> Option<T> { self.info.get(field)?.parse().ok() }

    fn sample(fields: &InfoDict, received: Timestamp) -> Self {
        let info = fields.iter().filter_map(|(name, value)| Some((name.clone(), from_redis_value_ref(value).ok()?))).collect::<BTreeMap<String, String>>();
        let counts = |text: &str| text.split(',').filter_map(|field| field.split_once('=')).filter_map(|(name, count)| Some((name.to_owned(), count.parse().ok()?))).collect();
        let databases = info.iter().filter_map(|(name, text)| Some((name.strip_prefix("db")?.parse().ok()?, counts(text)))).collect();
        let time = fields.get("server_time_usec").filter(|&time| time > 0).and_then(|time| Timestamp::from_microsecond(time).ok()).unwrap_or(received);
        Self { time, info, databases }
    }
}
