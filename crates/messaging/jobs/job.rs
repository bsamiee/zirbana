use core::{error::Error, marker::PhantomData, num::NonZero, str::FromStr, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::error::Report;

use jiff::Timestamp;
use opentelemetry::propagation::Extractor;
use opentelemetry::{Context, global::get_text_map_propagator, trace::TraceContextExt};
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, Value, to_raw_value};
use serde_with::{As, DeserializeFromStr, SerializeDisplay};
use tracing::Span;
use tracing_opentelemetry::{OpenTelemetrySpanExt, SetParentError};
use uuid::Uuid;

use crate::operation::NonnegativeDuration;
use crate::schedule::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENQUEUEING]

pub type NewRecord<M = Value> = NewJob<M, Records>;

#[derive(Debug, Clone, Copy)]
pub struct Jobs;

#[derive(Debug, Clone, Copy)]
pub struct Records;

#[derive(Debug, Clone, Serialize)]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct NewJob<M = Value, Kind = Jobs> {
    #[serde(rename = "message")]
    pub(crate) payload: Box<RawValue>,
    #[serde(flatten)]
    pub(crate) key: Option<JobKey> = None,
    pub(crate) delay: Option<PositiveDuration> = None,
    pub(crate) deadline: Option<PositiveDuration> = None,
    pub(crate) headers: BTreeMap<String, String>,
    #[serde(skip)]
    pub(crate) message: PhantomData<fn(&M, Kind)> = PhantomData,
}

impl<M, Kind> NewJob<M, Kind> {
    pub fn new(message: &M) -> serde_json::Result<Self>
    where M: Serialize {
        let context = Some(Span::current().context()).filter(TraceContextExt::has_active_span).unwrap_or_else(Context::current);
        let mut headers = HashMap::new();
        get_text_map_propagator(|propagator| propagator.inject_context(&context, &mut headers));
        Ok(Self { payload: to_raw_value(message)?, headers: headers.into_iter().collect(), .. })
    }

    pub fn with_key(self, name: String) -> Self { Self { key: Some(JobKey { name, retention: None }), ..self } }

    pub fn with_header(mut self, name: String, value: String) -> Self {
        self.headers.insert(name, value);
        self
    }

    pub fn untyped(self) -> NewJob<Value, Kind> {
        let Self { payload, key, delay, deadline, headers, message: _ } = self;
        NewJob { payload, key, delay, deadline, headers, .. }
    }
}

impl<M> NewJob<M> {
    pub fn with_retained_key(self, name: String, retention: PositiveDuration) -> Self { Self { key: Some(JobKey { name, retention: Some(retention) }), ..self } }
    pub fn with_delay(self, delay: PositiveDuration) -> Self { Self { delay: Some(delay), ..self } }
    pub fn with_deadline(self, deadline: PositiveDuration) -> Self { Self { deadline: Some(deadline), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct JobKey {
    #[serde(rename = "key")]
    pub(crate) name: String,
    #[serde(rename = "key_retention")]
    pub(crate) retention: Option<PositiveDuration>,
}

// --- [DELIVERIES]

pub trait IntoOutcome {
    fn into_outcome(self) -> Outcome;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Lease {
    pub id: Uuid,
    pub delivery: Uuid,
    pub attempt: NonZero<u32>,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Envelope {
    #[serde(flatten)]
    pub lease: Lease,
    #[schemars(with = "String")]
    pub enqueued: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub deadline: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
}

impl Envelope {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }

    pub(crate) fn continue_trace(&self, span: &Span) -> Result<(), SetParentError> {
        let sender = get_text_map_propagator(|propagator| propagator.extract_with_context(&Context::new(), self));
        sender.has_active_span().then(|| span.set_parent(sender)).transpose().map(drop)
    }
}

impl Extractor for Envelope {
    fn get(&self, key: &str) -> Option<&str> { self.headers.iter().rev().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, value)| value.as_str()) }
    fn keys(&self) -> Vec<&str> { self.headers.keys().map(String::as_str).collect() }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry {
        #[serde(default, deserialize_with = "As::<Option<NonnegativeDuration>>::deserialize")]
        #[schemars(with = "Option<PositiveDuration>")]
        delay: Option<Duration>,
        reason: Option<String>,
    },
    Failed {
        reason: Option<String>,
    },
    Diverged,
}

impl<E: Error> From<E> for Outcome {
    fn from(error: E) -> Self { Self::Retry { delay: None, reason: Some(Report::new(error).to_string()) } }
}

impl IntoOutcome for Outcome {
    fn into_outcome(self) -> Outcome { self }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum CancellationReason {
    Shutdown,
    Timeout,
    Expired,
    Lost,
    Suspended,
}

// --- [STATUS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Pending {
        leased: bool,
    },
    Completed {
        #[schemars(with = "String")]
        at: Timestamp,
    },
    Failed {
        #[schemars(with = "String")]
        at: Timestamp,
        cause: DeadLetterCause,
        #[serde(skip_serializing_if = "Option::is_none")]
        failure: Option<String>,
    },
    Cancelled {
        #[schemars(with = "String")]
        at: Timestamp,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DeadLetter {
    pub id: Uuid,
    pub attempt: u32,
    pub cause: DeadLetterCause,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[schemars(with = "String")]
    pub enqueued: Timestamp,
    #[schemars(with = "String")]
    pub finished: Timestamp,
    #[schemars(with = "Option<String>")]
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

impl DeadLetter {
    pub const fn occurrence(&self) -> Occurrence { Occurrence { finished: self.finished, id: self.id } }
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PendingEffect {
    pub key: Uuid,
    pub name: String,
    pub parent: Option<Uuid>,
    pub receipt: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, derive_more::FromStr, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum DeadLetterCause {
    Cancelled,
    Failed,
    Attempts,
    Expired,
    Diverged,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display, SerializeDisplay, DeserializeFromStr, schemars::JsonSchema)]
#[schemars(with = "String")]
#[display("{finished}/{id}")]
pub struct Occurrence {
    pub(crate) finished: Timestamp,
    pub(crate) id: Uuid,
}

impl FromStr for Occurrence {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts = text.split_once('/').and_then(|(finished, id)| Some((finished.parse::<Timestamp>().ok()?, id.parse().ok()?)));
        let stored = parts.filter(|(finished, _)| finished.subsec_nanosecond().unsigned_abs().is_multiple_of(1_000));
        stored.map(|(finished, id)| Self { finished, id }).ok_or_else(|| ParseError { text: text.to_owned(), expected: "the finish time in microseconds and the ID of a dead letter, joined by `/`" })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{text}` is not {expected}")]
pub struct ParseError {
    text: String,
    expected: &'static str,
}

#[derive(Debug, Clone)]
pub struct DeadLetterFilter {
    pub limit: NonZero<u16>,
    pub cause: Option<DeadLetterCause> = None,
    pub after: Option<Occurrence> = None,
    pub key: Option<String> = None,
    pub group: Option<String> = None,
}

impl From<NonZero<u16>> for DeadLetterFilter {
    fn from(limit: NonZero<u16>) -> Self { Self { limit, .. } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Replay {
    Queued,
    Unavailable,
    KeyInUse,
}

// --- [STREAMS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InitialPosition {
    #[default]
    #[display("start")]
    Start,
    #[display("end")]
    End,
    At(u64),
}

impl FromStr for InitialPosition {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "start" => Ok(Self::Start),
            "end" => Ok(Self::End),
            position => position.parse().map(Self::At).map_err(|_| ParseError { text: text.to_owned(), expected: "`start`, `end` or the number of a position in a stream" }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct StreamOrigin {
    pub group: String,
    pub position: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupChange {
    Applied,
    Absent,
    Busy,
    HeldDeadLetters,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl IntoOutcome for () {
    fn into_outcome(self) -> Outcome { Outcome::Completed }
}

impl<T: IntoOutcome, E: Into<Outcome>> IntoOutcome for Result<T, E> {
    fn into_outcome(self) -> Outcome { self.map_or_else(Into::into, T::into_outcome) }
}
