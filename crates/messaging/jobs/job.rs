use core::{error::Error, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::error::Report;

use jiff::Timestamp;
use opentelemetry::propagation::{Extractor, Injector};
use opentelemetry::{Context, global::get_text_map_propagator, trace::TraceContextExt};
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::As;
use tracing::Span;
use tracing_opentelemetry::{OpenTelemetrySpanExt, SetParentError};
use uuid::Uuid;

use crate::errors::JobsError;
use crate::schedule::{NonnegativeDuration, PositiveDuration};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENQUEUEING]

#[derive(Debug, Clone)]
pub struct NewJob {
    pub payload: Box<RawValue>,
    pub key: Option<String> = None,
    pub key_retention: Option<PositiveDuration> = None,
    pub delay: Option<PositiveDuration> = None,
    pub headers: BTreeMap<String, String>,
}

impl NewJob {
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> {
        let mut job = Self { payload: to_raw_value(payload)?, headers: BTreeMap::new(), .. };
        let context = Some(Span::current().context()).filter(TraceContextExt::has_active_span).unwrap_or_else(Context::current);
        get_text_map_propagator(|propagator| propagator.inject_context(&context, &mut job));
        Ok(job)
    }

    #[must_use]
    pub fn with_key(self, key: String) -> Self { Self { key: Some(key), ..self } }

    #[must_use]
    pub fn with_key_retention(self, duration: PositiveDuration) -> Self { Self { key_retention: Some(duration), ..self } }

    #[must_use]
    pub fn with_delay(self, delay: PositiveDuration) -> Self { Self { delay: Some(delay), ..self } }

    #[must_use]
    pub fn with_header(mut self, name: String, value: String) -> Self {
        self.headers.insert(name, value);
        self
    }
}

impl Injector for NewJob {
    fn set(&mut self, key: &str, value: String) { self.headers.insert(key.to_lowercase(), value); }
}

// --- [DELIVERIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "postgres", derive(sqlx::FromRow))]
pub struct Lease {
    pub id: Uuid,
    pub delivery: Uuid,
    #[cfg_attr(feature = "postgres", sqlx(try_from = "NonZero<i32>"))]
    pub attempt: NonZero<u32>,
}

impl Lease {
    #[must_use]
    pub const fn completion(&self, outcome: Outcome) -> Completion { Completion { id: self.id, delivery: self.delivery, outcome } }

    pub(crate) const fn lost(&self) -> JobsError { JobsError::LeaseLost { id: self.id, delivery: self.delivery } }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "postgres", derive(sqlx::FromRow))]
pub struct Envelope {
    #[serde(flatten)]
    #[cfg_attr(feature = "postgres", sqlx(flatten))]
    pub lease: Lease,
    #[cfg_attr(feature = "bindings", schemars(with = "String"))]
    #[cfg_attr(feature = "postgres", sqlx(try_from = "jiff_sqlx::Timestamp"))]
    pub enqueued: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    #[cfg_attr(feature = "postgres", sqlx(json))]
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
}

impl Envelope {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }

    pub fn continue_trace(&self, span: &Span) -> Result<(), SetParentError> {
        let sender = get_text_map_propagator(|propagator| propagator.extract_with_context(&Context::new(), self));
        sender.has_active_span().then(|| span.set_parent(sender)).transpose().map(drop)
    }
}

impl Extractor for Envelope {
    fn get(&self, key: &str) -> Option<&str> { self.headers.iter().rev().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, value)| value.as_str()) }

    fn keys(&self) -> Vec<&str> { self.headers.keys().map(String::as_str).collect() }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry {
        #[serde(default, deserialize_with = "As::<Option<NonnegativeDuration>>::deserialize")]
        #[cfg_attr(feature = "bindings", schemars(with = "Option<String>"))]
        delay: Option<Duration>,
        reason: Option<String>,
    },
    Failed {
        reason: Option<String>,
    },
    Diverged,
}

impl<E: Error> From<Result<(), E>> for Outcome {
    fn from(result: Result<(), E>) -> Self {
        match result {
            Ok(()) => Self::Completed,
            Err(error) => Self::Retry { delay: None, reason: Some(Report::new(error).to_string()) },
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub id: Uuid,
    pub delivery: Uuid,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct Cancellation {
    #[serde(flatten)]
    pub lease: Lease,
    pub reason: CancellationReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum CancellationReason {
    Timeout,
    Shutdown,
    Lost,
    Suspended,
}

// --- [JOB_STATUS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Pending {
        leased: bool,
    },
    Completed {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
    },
    Failed {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
        cause: DeadLetterCause,
        #[serde(skip_serializing_if = "Option::is_none")]
        failure: Option<String>,
    },
    Cancelled {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DeadLetter {
    pub id: Uuid,
    pub attempt: NonZero<u32>,
    pub cause: DeadLetterCause,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub enqueued: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub finished: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamOrigin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_effects: Vec<PendingEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PendingEffect {
    pub key: Uuid,
    pub name: String,
    pub parent: Option<Uuid>,
    pub receipt: Option<String>,
}

impl DeadLetter {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, derive_more::FromStr)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum DeadLetterCause {
    Cancelled,
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Clone)]
pub struct DeadLetterFilter {
    pub limit: NonZero<u16>,
    pub cause: Option<DeadLetterCause> = None,
    pub after: Option<(Timestamp, Uuid)> = None,
    pub key: Option<String> = None,
    pub group: Option<String> = None,
}

impl From<NonZero<u16>> for DeadLetterFilter {
    fn from(limit: NonZero<u16>) -> Self { Self { limit, .. } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum Replay {
    Queued,
    Unavailable,
    KeyInUse,
}

// --- [STREAMS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum InitialPosition {
    #[default]
    Start,
    End,
    At(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamOrigin {
    pub group: String,
    pub position: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum GroupChange {
    Applied,
    Absent,
    Busy,
    HeldDeadLetters,
}
