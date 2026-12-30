use core::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_with::As;
use uuid::Uuid;

use crate::schedule::{NonnegativeDuration, truncate_interval};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPERATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Operation {
    #[display("step {name}")]
    Step { name: String },
    #[display("step {name}")]
    Effect { name: String },
    #[display("sleep")]
    Sleep {
        #[serde(deserialize_with = "As::<NonnegativeDuration>::deserialize")]
        #[cfg_attr(feature = "bindings", schemars(with = "crate::schedule::Microseconds"))]
        duration: Duration,
    },
    #[display("wait {name}")]
    Wait {
        name: String,
        #[serde(deserialize_with = "As::<NonnegativeDuration>::deserialize")]
        #[cfg_attr(feature = "bindings", schemars(with = "crate::schedule::Microseconds"))]
        timeout: Duration,
    },
    #[display("completion")]
    Completion,
}

impl Operation {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Step { name } | Self::Effect { name } | Self::Wait { name, .. } => name,
            Self::Sleep { .. } => "sleep",
            Self::Completion => "completion",
        }
    }

    #[must_use]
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

// --- [CALLS]

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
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

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Opened(Reservation),
    Recorded(Box<RawValue>),
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct Reservation {
    pub key: Uuid,
    pub unknown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
}

impl Reservation {
    pub(crate) const fn new(key: Uuid) -> Self { Self { key, unknown: false, receipt: None } }
}
