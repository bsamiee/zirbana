use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{Span, SpanRelativeTo, Timestamp};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_with::{MapPreventDuplicates, serde_as};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum StoreKind {
    Memory,
    Postgres,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Timeout,
    Shutdown,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time(Duration);

impl Time {
    #[must_use]
    pub const fn new(length: Duration) -> Option<Self> {
        match length {
            Duration::ZERO => None,
            _ => Some(Self(length)),
        }
    }

    #[must_use]
    pub const fn get(self) -> Duration { self.0 }
}

impl<'de> Deserialize<'de> for Time {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let span = Span::deserialize(deserializer)?;
        match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if length.is_positive() => Ok(Self(length.unsigned_abs())),
            Ok(_) => Err(D::Error::custom(format_args!("`{span:#}` is not above zero"))),
            Err(source) => Err(D::Error::custom(format_args!("`{span:#}` has no fixed length: {source}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempts(u32);

impl Attempts {
    const MOST: u32 = i32::MAX.cast_unsigned() - 1;

    #[must_use]
    pub const fn new(count: u32) -> Option<Self> {
        match count {
            1..=Self::MOST => Some(Self(count)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u32 { self.0 }
}

impl<'de> Deserialize<'de> for Attempts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let count = u32::deserialize(deserializer)?;
        Self::new(count).ok_or_else(|| D::Error::custom(format_args!("{count} attempts lie outside 1 to {}", Self::MOST)))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "store", rename_all = "lowercase", deny_unknown_fields)]
pub enum Queue {
    Memory,
    Postgres { url: String, name: String },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Queue(Queue),
}

impl Source {
    #[must_use]
    pub const fn store(&self) -> StoreKind {
        match self {
            Self::Queue(Queue::Memory) => StoreKind::Memory,
            Self::Queue(Queue::Postgres { url: _, name: _ }) => StoreKind::Postgres,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retry {
    pub attempts: Attempts,
    pub cap: Time,
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(manual_default_field_values, reason = "Field defaults are a nightly feature"))]
impl Default for Retry {
    fn default() -> Self { Self { attempts: const { Attempts::new(5).unwrap() }, cap: const { Time::new(Duration::from_mins(5)).unwrap() } } }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub source: Source,
    pub timeout: Option<Time>,
    #[serde(default)]
    pub retry: Retry,
}

#[derive(Debug, Serialize)]
pub struct Envelope {
    pub id: String,
    pub delivery: String,
    pub attempt: NonZero<u32>,
    pub enqueued: Timestamp,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Poll {
    Work(Envelope),
    Cancel { id: String, reason: Reason },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry { delay: Option<Time> },
    Failed,
    Diverged,
}

#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub payload: Box<RawValue>,
    pub key: Option<String>,
    pub delay: Option<Time>,
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shutdown {
    pub grace: Time,
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(manual_default_field_values, reason = "Field defaults are a nightly feature"))]
impl Default for Shutdown {
    fn default() -> Self { Self { grace: const { Time::new(Duration::from_secs(8)).unwrap() } } }
}
