use core::time::Duration;

use jiff::{SignedDuration, Span};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::value::RawValue;
use serde_with::{As, DeserializeAs};
use uuid::Uuid;

use crate::errors::ErrorCode;
use crate::schedule::{PositiveDuration, duration_with_fixed_days};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPERATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Operation {
    #[display("step {name}")]
    Step { name: String },
    #[display("step {name}")]
    Effect { name: String },
    #[display("sleep")]
    Sleep {
        #[serde(deserialize_with = "As::<NonnegativeDuration>::deserialize")]
        #[schemars(with = "PositiveDuration")]
        duration: Duration,
    },
    #[display("wait {name}")]
    Wait {
        name: String,
        #[serde(deserialize_with = "As::<NonnegativeDuration>::deserialize")]
        #[schemars(with = "PositiveDuration")]
        timeout: Duration,
    },
    #[display("completion")]
    Completion,
}

impl Operation {
    pub fn name(&self) -> &str {
        match self {
            Self::Step { name } | Self::Effect { name } | Self::Wait { name, .. } => name,
            Self::Sleep { .. } => "sleep",
            Self::Completion => "completion",
        }
    }

    pub const fn suspends(&self) -> bool { matches!(self, Self::Sleep { .. } | Self::Wait { .. }) }

    pub(crate) fn delay(&self) -> Option<Duration> {
        match self {
            Self::Sleep { duration } | Self::Wait { timeout: duration, .. } => Some(truncate_interval(*duration)),
            Self::Step { .. } | Self::Effect { .. } | Self::Completion => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalResult {
    Signal(Box<RawValue>),
    Timeout,
}

// --- [DURATIONS]

pub(crate) struct NonnegativeDuration;

impl<'de> DeserializeAs<'de, Duration> for NonnegativeDuration {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        duration_with_fixed_days(Span::deserialize(deserializer)?).map(|length| length.max(SignedDuration::ZERO).unsigned_abs()).map_err(D::Error::custom)
    }
}

// --- [CALLS]

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Action {
    Open {
        within: Option<u32>,
        #[serde(skip)]
        branch: String,
        operation: Operation,
    },
    Record {
        #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
        result: Option<Box<RawValue>>,
        receipt: Option<String>,
    },
    Prepare,
    Read,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Opened(Reservation),
    Recorded(Box<RawValue>),
}

impl Answer {
    pub(crate) fn null() -> Self { Self::Recorded(RawValue::NULL.to_owned()) }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Reservation {
    pub key: Uuid,
    pub unknown: bool = false,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String> = None,
}

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Failure {
    pub reason: Option<String>,
    #[serde(deserialize_with = "ErrorCode::deserialize_state")]
    #[schemars(with = "Option<String>")]
    pub code: Option<ErrorCode>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn truncate_interval(length: Duration) -> Duration {
    let length = length.min(PositiveDuration::MAX.get());
    Duration::new(length.as_secs(), length.subsec_micros() * 1_000)
}
