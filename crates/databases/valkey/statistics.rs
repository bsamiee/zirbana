use core::fmt;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
pub enum Reading {
    Count(u64),
    #[display("{}", if *_0 { "in order" } else { "failing" })]
    Health(bool),
    Text(String),
}

impl Reading {
    pub fn number(&self) -> Option<u64> {
        match self {
            Self::Count(count) => Some(*count),
            Self::Health(state) => Some((*state).into()),
            Self::Text(_) => None,
        }
    }
}

impl From<&str> for Reading {
    fn from(value: &str) -> Self {
        match (value, value.parse::<u64>()) {
            ("ok" | "up", _) => Self::Health(true),
            ("err" | "down", _) => Self::Health(false),
            (_, Ok(count)) if count.to_string() == value => Self::Count(count),
            _ => Self::Text(value.to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ServerSample {
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub time: Timestamp,
    pub info: BTreeMap<String, Reading>,
    pub databases: BTreeMap<u32, BTreeMap<String, u64>>,
}

impl ServerSample {
    pub fn from_info(reply: &str, received: Timestamp) -> Self {
        let fields = reply.lines().filter_map(|line| line.split_once(':'));
        let counts = |text: &str| text.split(',').filter_map(|field| field.split_once('=')).filter_map(|(name, count)| Some((name.to_owned(), count.parse().ok()?))).collect();
        let (databases, info): (_, BTreeMap<_, _>) = fields.partition_map(|(name, value)| match name.strip_prefix("db").map(str::parse::<u32>) {
            Some(Ok(id)) => Either::Left((id, counts(value))),
            Some(Err(_)) | None => Either::Right((name.to_owned(), Reading::from(value))),
        });
        let clock = info.get("server_time_usec").and_then(Reading::number).and_then(|time| Timestamp::from_microsecond(time.try_into().ok()?).ok());
        Self { time: clock.unwrap_or(received), info, databases }
    }

    pub fn keys(&self) -> u64 { self.databases.values().filter_map(|counts| counts.get("keys")).sum() }
    pub fn max_memory(&self) -> Option<u64> { self.info.get("maxmemory")?.number() }
}

impl fmt::Display for ServerSample {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let field = |name| self.info.get(name).map_or_else(|| "unknown".to_owned(), Reading::to_string);
        let version = if self.info.contains_key("valkey_version") { "valkey_version" } else { "redis_version" };
        writeln!(out, "  Redis-compatible server {} ({}) at {}", field(version), field("role"), self.time)?;
        let [clients, blocked, memory, limit, evicted] = ["connected_clients", "blocked_clients", "used_memory_human", "maxmemory_human", "evicted_keys"].map(field);
        writeln!(out, "  Clients {clients} · blocked {blocked} · memory {memory} (maxmemory {limit}) · evicted {evicted} keys")?;
        self.info.iter().filter(|(_, reading)| **reading == Reading::Health(false)).try_for_each(|(name, state)| writeln!(out, "  {name} is {state}"))?;
        self.databases.iter().try_for_each(|(id, counts)| {
            let [keys, expires] = ["keys", "expires"].map(|name| counts.get(name).copied().unwrap_or_default());
            writeln!(out, "  Database {id} · {keys} keys, {expires} with expiry")
        })
    }
}
