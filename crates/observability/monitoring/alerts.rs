use core::fmt;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::fmt::{StdFmtWrite, friendly::SpanPrinter};
use jiff::{Span, SpanRelativeTo, Timestamp};
use serde::{Deserialize, Serialize};

use crate::InvalidSetting;

// --- [MODULES] -------------------------------------------------------------------------

cfg_select! {
    feature = "storage" => {
        mod deliveries;
        mod occurrences;
        mod peers;
        mod receivers;
    }
    _ => {}
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display, strum::EnumString)]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[display("{rule} · {definition}{}", labels(subject))]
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
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub since: Option<Timestamp>,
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
    Only(BTreeMap<String, String>),
    Continued,
}

impl Coverage {
    pub fn is_unread(&self, subject: &BTreeMap<String, String>) -> bool {
        let covers = |source: &BTreeMap<String, String>| source.iter().all(|(label, value)| subject.get(label).is_some_and(|stated| lies_within(stated, value)));
        match self {
            Self::Except(unread) => unread.iter().any(covers),
            Self::Only(_) | Self::Continued => false,
        }
    }
}

impl Default for Coverage {
    fn default() -> Self { Self::Except(BTreeSet::new()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn labels(subject: &BTreeMap<String, String>) -> impl fmt::Display { fmt::from_fn(move |out| subject.iter().try_for_each(|(name, value)| write!(out, " · {name}={value}"))) }

pub(crate) fn lies_within(path: &str, parent: &str) -> bool { path.strip_prefix(parent).is_some_and(|rest| parent.is_empty() || rest.is_empty() || rest.starts_with('/')) }

pub(crate) fn parse_duration(text: &str) -> Option<Duration> { text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).ok() }
pub(crate) fn format_duration(length: Duration) -> impl fmt::Display { fmt::from_fn(move |out| SpanPrinter::new().print_unsigned_duration(&length, StdFmtWrite(out)).map_err(|_| fmt::Error)) }

// --- [EXPORTS] -------------------------------------------------------------------------

cfg_select! {
    feature = "storage" => {
        pub use deliveries::{Delivery, DeliveryFailure, DeliveryReport, DeliveryState, Recipient, Resend, Withheld};
        pub use occurrences::{History, Occurrence, Silence};
        pub use peers::Peers;
        pub use receivers::{DeliveryError, Notification, Receiver};
    }
    _ => {}
}
