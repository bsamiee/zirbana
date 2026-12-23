use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::{MapPreventDuplicates, serde_as};

use crate::propagation::current_headers;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StreamRecord {
    pub payload: Box<RawValue>,
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl StreamRecord {
    pub fn new(payload: &impl Serialize) -> serde_json::Result<Self> { Ok(Self { payload: to_raw_value(payload)?, headers: current_headers() }) }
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CommitPolicy {
    #[default]
    Immediate,
    Windowed,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct StreamOrigin {
    pub group: String,
    pub position: i64,
}
