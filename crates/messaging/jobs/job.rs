use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::dead_letters::DeadLetterCause;
use crate::duration::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending { leased: bool },
    Completed { at: Timestamp },
    Failed { at: Timestamp, cause: DeadLetterCause },
    Cancelled { at: Timestamp },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct Lease {
    pub id: String,
    pub delivery: String,
    pub attempt: NonZero<u32>,
}

impl Lease {
    #[must_use]
    pub fn completion(&self, outcome: Outcome) -> Completion {
        let Self { id, delivery, .. } = self;
        Completion { id: id.clone(), delivery: delivery.clone(), outcome }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry { delay: Option<PositiveDuration> },
    Failed,
    Diverged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum CancellationReason {
    Timeout,
    Shutdown,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct Cancellation {
    #[serde(flatten)]
    pub lease: Lease,
    pub reason: CancellationReason,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub id: String,
    pub delivery: String,
    pub outcome: Outcome,
}
