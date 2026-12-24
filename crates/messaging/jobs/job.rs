use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};

use jiff::Timestamp;
use opentelemetry::Context;
use opentelemetry::global::get_text_map_propagator;
use opentelemetry::propagation::Extractor;
use opentelemetry::trace::TraceContextExt;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tracing::Span;
use tracing_opentelemetry::{OpenTelemetrySpanExt, SetParentError};

use crate::duration::PositiveDuration;
use crate::errors::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SENDS]

#[derive(Debug, Clone)]
pub struct NewJob {
    pub payload: Box<RawValue>,
    pub key: Option<String>,
    pub delay: Option<PositiveDuration>,
    pub headers: BTreeMap<String, String>,
}

impl NewJob {
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> {
        let mut headers = HashMap::new();
        let context = Some(Span::current().context()).filter(TraceContextExt::has_active_span).unwrap_or_else(Context::current);
        get_text_map_propagator(|propagator| propagator.inject_context(&context, &mut headers));
        Ok(Self { payload: to_raw_value(payload)?, key: None, delay: None, headers: headers.into_iter().collect() })
    }

    #[must_use]
    pub fn with_key(self, key: String) -> Self { Self { key: Some(key), ..self } }

    #[must_use]
    pub fn with_delay(self, delay: PositiveDuration) -> Self { Self { delay: Some(delay), ..self } }

    #[must_use]
    pub fn with_header(mut self, name: String, value: String) -> Self {
        self.headers.insert(name, value);
        self
    }
}

struct HeaderValues<'job>(&'job BTreeMap<String, String>);

impl Extractor for HeaderValues<'_> {
    fn get(&self, key: &str) -> Option<&str> { self.0.get(key).or_else(|| self.0.iter().find_map(|(header, value)| header.eq_ignore_ascii_case(key).then_some(value))).map(String::as_str) }

    fn keys(&self) -> Vec<&str> { self.0.keys().map(String::as_str).collect() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum InitialPosition {
    #[default]
    Start,
    End,
    At(u64),
}

// --- [DELIVERIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "postgres", derive(sqlx::FromRow))]
pub struct Lease {
    pub id: String,
    pub delivery: String,
    #[cfg_attr(feature = "postgres", sqlx(try_from = "NonZero<i32>"))]
    pub attempt: NonZero<u32>,
}

impl Lease {
    #[must_use]
    pub fn completion(&self, outcome: Outcome) -> Completion { Completion { id: self.id.clone(), delivery: self.delivery.clone(), outcome } }

    pub(crate) fn lost(&self) -> JobsError { JobsError::LeaseLost { id: self.id.clone(), delivery: self.delivery.clone() } }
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
        let sender = get_text_map_propagator(|propagator| propagator.extract_with_context(&Context::new(), &HeaderValues(&self.headers)));
        sender.has_active_span().then(|| span.set_parent(sender)).transpose().map(drop)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry { delay: Option<PositiveDuration> },
    Failed,
    Diverged,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub id: String,
    pub delivery: String,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
}

// --- [RESULTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending { leased: bool },
    Completed { at: Timestamp },
    Failed { at: Timestamp, cause: DeadLetterCause },
    Cancelled { at: Timestamp },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "postgres", derive(sqlx::FromRow))]
pub struct DeadLetter {
    pub id: String,
    #[cfg_attr(feature = "postgres", sqlx(try_from = "NonZero<i32>"))]
    pub attempt: NonZero<u32>,
    pub cause: DeadLetterCause,
    #[cfg_attr(feature = "postgres", sqlx(try_from = "jiff_sqlx::Timestamp"))]
    pub enqueued: Timestamp,
    #[cfg_attr(feature = "postgres", sqlx(try_from = "jiff_sqlx::Timestamp"))]
    pub finished: Timestamp,
    #[cfg_attr(feature = "postgres", sqlx(json))]
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "postgres", sqlx(json(nullable)))]
    pub stream: Option<StreamOrigin>,
}

impl DeadLetter {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum DeadLetterCause {
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOrigin {
    pub group: String,
    pub position: i64,
}

#[derive(Debug, Clone)]
pub struct DeadLetterFilter {
    pub limit: NonZero<u16>,
    pub cause: Option<DeadLetterCause>,
    pub after: Option<(Timestamp, String)>,
}

impl From<NonZero<u16>> for DeadLetterFilter {
    fn from(limit: NonZero<u16>) -> Self { Self { limit, cause: None, after: None } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum Replay {
    Queued,
    Unavailable,
    KeyInUse,
}
