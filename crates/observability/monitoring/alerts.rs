use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display, strum::EnumString, strum::VariantArray)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Severity {
    Info,
    #[default]
    Warning,
    Error,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display, strum::EnumString)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum AlertState {
    Clear,
    Undetermined,
    Firing,
}

impl AlertState {
    #[must_use]
    pub const fn decided(certain: bool, possible: bool) -> Self {
        match (certain, possible) {
            (true, _) => Self::Firing,
            (false, true) => Self::Undetermined,
            (false, false) => Self::Clear,
        }
    }
}

impl From<bool> for AlertState {
    fn from(is_firing: bool) -> Self { Self::decided(is_firing, is_firing) }
}

// --- [RULES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[display("{name}={condition}")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "{Condition}Rule"))]
pub struct Rule<Condition> {
    pub name: String,
    pub severity: Severity,
    pub condition: Condition,
}

impl<Condition: FromStr<Err = InvalidSetting>> FromStr for Rule<Condition> {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_name = |name: &str| !name.is_empty() && !name.contains(|character: char| character == ':' || character.is_whitespace());
        let (name, condition) = text
            .split_once('=')
            .filter(|(name, _)| is_name(name))
            .ok_or_else(|| InvalidSetting::new("alert", format!("`{text}` starts with no rule name and `=`, as `disk=above:0.9:10m:3m` does, where the name has no space or colon")))?;
        Ok(Self { name: name.to_owned(), severity: Severity::default(), condition: condition.parse()? })
    }
}

// --- [ALERTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AlertIdentity {
    pub definition: String,
    pub rule: String,
    pub subject: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Alert<Evidence> {
    pub rule: String,
    pub subject: BTreeMap<String, String>,
    pub state: AlertState,
    pub severity: Severity,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation<Evidence> {
    pub rules: BTreeSet<String>,
    pub alerts: Vec<Alert<Evidence>>,
    pub coverage: Coverage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Coverage {
    Except(BTreeSet<BTreeMap<String, String>>),
    Continued,
}

impl Default for Coverage {
    fn default() -> Self { Self::Except(BTreeSet::new()) }
}
