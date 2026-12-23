use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::{MapPreventDuplicates, serde_as};

use crate::duration::PositiveDuration;
use crate::propagation::current_headers;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Deserialize)]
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
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> { Ok(Self { payload: to_raw_value(payload)?, key: None, delay: None, headers: current_headers() }) }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueKind {
    Queue,
    Stream,
}
