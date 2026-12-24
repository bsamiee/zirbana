use core::num::NonZero;
#[cfg(feature = "postgres")]
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use jiff::Timestamp;
use opentelemetry::Context;
use opentelemetry::global::get_text_map_propagator;
use opentelemetry::propagation::Extractor;
use opentelemetry::trace::TraceContextExt;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::{MapPreventDuplicates, serde_as};
use tracing::Span;
use tracing_opentelemetry::{OpenTelemetrySpanExt, SetParentError};

use crate::duration::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SENDS]

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NewJob {
    pub payload: Box<RawValue>,
    pub key: Option<String>,
    pub delay: Option<PositiveDuration>,
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl NewJob {
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> { Ok(Self { payload: to_raw_value(payload)?, key: None, delay: None, headers: sender_context() }) }

    #[must_use]
    pub fn with_key(self, key: String) -> Self { Self { key: Some(key), ..self } }

    #[must_use]
    pub fn with_delay(self, delay: PositiveDuration) -> Self { Self { delay: Some(delay), ..self } }

    #[must_use]
    pub fn with_header(mut self, name: String, value: String) -> Self {
        self.headers.insert(name, value);
        self
    }

    pub(crate) fn with_sender_context(mut self) -> Self {
        let sender = sender_context();
        (!self.holds_context(&sender)).then(|| self.headers.extend(sender));
        self
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn sender_headers(&self, sender: &BTreeMap<String, String>) -> Cow<'_, BTreeMap<String, String>> {
        if sender.is_empty() || self.holds_context(sender) {
            Cow::Borrowed(&self.headers)
        } else {
            Cow::Owned(self.headers.iter().chain(sender).map(|(name, value)| (name.clone(), value.clone())).collect())
        }
    }

    fn holds_context(&self, sender: &BTreeMap<String, String>) -> bool {
        self.headers.keys().any(|header| header.eq_ignore_ascii_case("traceparent") || sender.keys().any(|name| header.eq_ignore_ascii_case(name)))
    }
}

pub(crate) fn sender_context() -> BTreeMap<String, String> {
    let mut headers = HashMap::new();
    let context = Some(Span::current().context()).filter(TraceContextExt::has_active_span).unwrap_or_else(Context::current);
    get_text_map_propagator(|propagator| propagator.inject_context(&context, &mut headers));
    headers.into_iter().collect()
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
pub struct Lease {
    pub id: String,
    pub delivery: String,
    pub attempt: NonZero<u32>,
}

impl Lease {
    #[must_use]
    pub fn completion(&self, outcome: Outcome) -> Completion { Completion { id: self.id.clone(), delivery: self.delivery.clone(), outcome } }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct Envelope<T = Box<RawValue>> {
    #[serde(flatten)]
    pub lease: Lease,
    #[cfg_attr(feature = "bindings", schemars(with = "String"))]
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

impl<T> Envelope<T> {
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
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct DeadLetter {
    pub id: String,
    pub attempt: NonZero<u32>,
    pub cause: DeadLetterCause,
    #[cfg_attr(feature = "bindings", schemars(with = "String"))]
    pub enqueued: Timestamp,
    #[cfg_attr(feature = "bindings", schemars(with = "String"))]
    pub finished: Timestamp,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamOrigin>,
}

impl DeadLetter {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum DeadLetterCause {
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Replay {
    Queued,
    Unavailable,
    KeyInUse,
}
