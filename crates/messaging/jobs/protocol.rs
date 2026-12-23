use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::{MapPreventDuplicates, serde_as};

use crate::schedule::Cron;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Timeout,
    Shutdown,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum InitialPosition {
    #[default]
    Start,
    End,
    At(u64),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StreamCommit {
    #[default]
    Immediate,
    Windowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "snake_case"))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Replay {
    Queued,
    Unavailable,
    KeyInUse,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct PositiveDuration(Duration);

impl PositiveDuration {
    const MOST: Duration = Duration::from_micros(i64::MAX.cast_unsigned());

    #[must_use]
    pub const fn new(length: Duration) -> Option<Self> {
        match length {
            Duration::ZERO => None,
            _ if length.subsec_nanos().is_multiple_of(1_000) && length.as_micros() <= Self::MOST.as_micros() => Some(Self(length)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> Duration { self.0 }

    #[must_use]
    pub const fn week() -> Self { Self(Duration::from_hours(7 * 24)) }
}

impl Serialize for PositiveDuration {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        SignedDuration::try_from(self.0).map_err(serde::ser::Error::custom)?.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PositiveDuration {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let span = Span::deserialize(deserializer)?;
        match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if !length.is_positive() => Err(serde::de::Error::custom(format_args!("`{span:#}` is not above zero"))),
            Ok(length) if length.unsigned_abs() > Self::MOST => Err(serde::de::Error::custom(format_args!("`{span:#}` exceeds {} microseconds", Self::MOST.as_micros()))),
            Ok(length) => Self::new(length.unsigned_abs()).ok_or_else(|| serde::de::Error::custom(format_args!("`{span:#}` holds a part of a microsecond"))),
            Err(source) => Err(serde::de::Error::custom(format_args!("`{span:#}` has no fixed length: {source}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct Attempts(#[cfg_attr(feature = "schemars", schemars(range(min = 1, max = Attempts::MOST)))] u32);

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
        Self::new(count).ok_or_else(|| serde::de::Error::custom(format_args!("{count} attempts lie outside 1 to {}", Self::MOST)))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "store", rename_all = "lowercase", deny_unknown_fields)]
pub enum Queue {
    Memory {
        #[serde(default = "PositiveDuration::week")]
        retention: PositiveDuration,
    },
    Postgres {
        url: String,
        name: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "store", rename_all = "lowercase", deny_unknown_fields)]
pub enum Stream {
    Postgres {
        url: String,
        name: String,
        app: String,
        worker: String,
        #[serde(default)]
        from: InitialPosition,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Source {
    Queue(Queue),
    Stream(Stream),
    Schedule { cron: Cron, into: Queue },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct Retry {
    pub attempts: Attempts,
    pub cap: PositiveDuration,
    pub initial: PositiveDuration,
    pub jitter: bool,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            attempts: const { Attempts::new(5).unwrap() },
            cap: const { PositiveDuration::new(Duration::from_mins(5)).unwrap() },
            initial: const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
            jitter: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub source: Source,
    pub timeout: Option<PositiveDuration>,
    #[serde(default)]
    pub retry: Retry,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Poll {
    pub slots: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Lease {
    pub id: String,
    pub delivery: String,
    pub attempt: NonZero<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Envelope<T = Box<RawValue>> {
    #[serde(flatten)]
    pub lease: Lease,
    #[cfg_attr(feature = "schemars", schemars(with = "String"))]
    pub enqueued: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    pub headers: BTreeMap<String, String>,
    pub payload: T,
}

impl Envelope {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }

    pub(crate) fn into_decoded<T: serde::de::DeserializeOwned>(self) -> Envelope<Result<T, serde_path_to_error::Error<serde_json::Error>>> {
        let payload = self.decode();
        let Self { lease, enqueued, position, headers, payload: _ } = self;
        Envelope { lease, enqueued, position, headers, payload }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum DeadCause {
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct StreamOrigin {
    pub group: String,
    pub position: i64,
}

#[derive(Debug, Clone)]
pub struct DeadFilter {
    pub limit: NonZero<u16>,
    pub cause: Option<DeadCause>,
    pub after: Option<(Timestamp, String)>,
}

impl From<NonZero<u16>> for DeadFilter {
    fn from(limit: NonZero<u16>) -> Self { Self { limit, cause: None, after: None } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending { leased: bool },
    Completed { at: Timestamp },
    Failed { at: Timestamp, cause: DeadCause },
    Cancelled { at: Timestamp },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DeadLetter {
    pub id: String,
    pub attempt: NonZero<u32>,
    pub cause: DeadCause,
    #[cfg_attr(feature = "schemars", schemars(with = "String"))]
    pub enqueued: Timestamp,
    #[cfg_attr(feature = "schemars", schemars(with = "String"))]
    pub finished: Timestamp,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamOrigin>,
}

impl DeadLetter {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }
}

impl Lease {
    #[must_use]
    pub fn completion(&self, outcome: Outcome) -> Complete {
        let Self { id, delivery, .. } = self;
        Complete { id: id.clone(), delivery: delivery.clone(), outcome }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Cancel {
    #[serde(flatten)]
    pub lease: Lease,
    pub reason: Reason,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Work(Envelope),
    Cancel(Cancel),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry { delay: Option<PositiveDuration> },
    Failed,
    Diverged,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Complete {
    pub id: String,
    pub delivery: String,
    pub outcome: Outcome,
}

#[serde_as]
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Send {
    pub payload: Box<RawValue>,
    pub key: Option<String>,
    pub delay: Option<PositiveDuration>,
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl Send {
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> { Ok(Self { payload: to_raw_value(payload)?, key: None, delay: None, headers: BTreeMap::new() }) }

    #[must_use]
    pub fn with_key(mut self, key: String) -> Self {
        self.key = Some(key);
        self
    }

    #[must_use]
    pub const fn with_delay(mut self, delay: PositiveDuration) -> Self {
        self.delay = Some(delay);
        self
    }

    #[must_use]
    pub fn with_header(mut self, name: String, value: String) -> Self {
        self.headers.insert(name, value);
        self
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub payload: Box<RawValue>,
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl Record {
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> { Ok(Self { payload: to_raw_value(payload)?, headers: BTreeMap::new() }) }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct Stop {
    pub grace: PositiveDuration,
}

impl Default for Stop {
    fn default() -> Self { Self { grace: const { PositiveDuration::new(Duration::from_secs(8)).unwrap() } } }
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Call {
    Step {
        id: String,
        delivery: String,
        name: String,
        #[serde(default, deserialize_with = "present")]
        result: Option<Box<RawValue>>,
    },
    Sleep {
        id: String,
        delivery: String,
        duration: PositiveDuration,
    },
    Wait {
        id: String,
        delivery: String,
        name: String,
        timeout: PositiveDuration,
    },
    Emit {
        queue: String,
        name: String,
        payload: Box<RawValue>,
    },
    Key {
        id: String,
        name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Waited {
    Event(Box<RawValue>),
    Timeout,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Reply {
    Step {
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Box<RawValue>>,
    },
    Sleep(bool),
    Wait(Option<Waited>),
    Emit(usize),
    Key(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn present<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where D: Deserializer<'de> {
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Queue,
    Stream,
}
