use core::{cmp::Ordering, fmt, str::FromStr, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::InvalidSetting;
use crate::timing::{format_duration, parse_duration};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AlertIdentity {
    pub definition: String,
    pub rule: String,
    pub subject: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Severity {
    Info,
    #[default]
    Warning,
    Error,
    Critical,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alert<Evidence> {
    pub rule: String,
    pub subject: BTreeMap<String, String>,
    pub firing: Option<bool>,
    pub evidence: Evidence,
}

#[cfg(feature = "storage")]
impl Alert<ThresholdState> {
    #[must_use]
    pub fn matches_metric(&self, metric: &str, service: Option<&str>) -> bool {
        self.subject.get("metric").is_some_and(|name| zirbana_telemetry::metrics::families(name).any(|family| family == metric))
            && service.is_none_or(|service| self.subject.get(opentelemetry_semantic_conventions::attribute::SERVICE_NAME).is_some_and(|name| name == service))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThresholdRule {
    pub name: String,
    pub bound: Bound,
    pub held: Duration,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bound {
    Above { limit: f64, fresh_for: Duration },
    Below { limit: f64, fresh_for: Duration },
    Absent,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThresholdState {
    pub rule: ThresholdRule,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub since: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<(String, f64)>"))]
    pub latest: Option<(Timestamp, f64)>,
}

impl FromStr for ThresholdRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let grammar = "name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held, such as queue=above:1000:10m:3m";
        parse_rule(text, grammar, |name, fields| {
            let finite = |limit: &str| limit.parse::<f64>().ok().filter(|limit| limit.is_finite());
            let (bound, held) = match *fields {
                ["above", limit, held, fresh_for] => Some((Bound::Above { limit: finite(limit)?, fresh_for: parse_duration(fresh_for)? }, held)),
                ["below", limit, held, fresh_for] => Some((Bound::Below { limit: finite(limit)?, fresh_for: parse_duration(fresh_for)? }, held)),
                ["absent", held] => Some((Bound::Absent, held)),
                _ => None,
            }?;
            Some(Self { name: name.to_owned(), bound, held: parse_duration(held)? })
        })
    }
}

impl fmt::Display for ThresholdRule {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, held) = (&self.name, format_duration(self.held));
        match self.bound {
            Bound::Above { limit, fresh_for } => write!(out, "{name}=above:{limit}:{held}:{}", format_duration(fresh_for)),
            Bound::Below { limit, fresh_for } => write!(out, "{name}=below:{limit}:{held}:{}", format_duration(fresh_for)),
            Bound::Absent => write!(out, "{name}=absent:{held}"),
        }
    }
}

impl ThresholdRule {
    #[must_use]
    pub const fn period(&self) -> Duration {
        match self.bound {
            Bound::Above { fresh_for, .. } | Bound::Below { fresh_for, .. } => self.held.saturating_add(fresh_for),
            Bound::Absent => self.held,
        }
    }

    pub fn evaluate(&self, subject: BTreeMap<String, String>, samples: impl IntoIterator<Item = (Timestamp, f64)>, through: Timestamp) -> Alert<ThresholdState> {
        let mut samples = samples.into_iter().filter(|(at, value)| *at <= through && !value.is_nan()).collect::<Vec<_>>();
        samples.sort_by_key(|(at, _)| *at);
        let latest = samples.last().copied();
        let age = |at: Timestamp| through.duration_since(at).unsigned_abs();
        let breached = |side: Ordering, limit: f64, fresh_for: Duration| {
            let contiguous = samples.chunk_by(|(before, _), (after, _)| after.duration_since(*before).unsigned_abs() <= fresh_for).next_back().unwrap_or_default();
            let run = contiguous.rsplit(|(_, value)| value.partial_cmp(&limit) != Some(side)).next().unwrap_or_default();
            let firing = match run {
                [] => Some(false),
                [(began, _), ..] if latest.is_some_and(|(last, _)| last.duration_since(*began).unsigned_abs() >= self.held) => Some(true),
                _ => (run.len() < contiguous.len()).then_some(false),
            };
            (run.first().copied(), latest.filter(|(at, _)| age(*at) <= fresh_for).and(firing))
        };
        let (began, firing) = match self.bound {
            Bound::Above { limit, fresh_for } => breached(Ordering::Greater, limit, fresh_for),
            Bound::Below { limit, fresh_for } => breached(Ordering::Less, limit, fresh_for),
            Bound::Absent => (latest, Some(latest.is_none_or(|(at, _)| age(at) >= self.held))),
        };
        let evidence = ThresholdState { rule: self.clone(), since: began.map(|(at, _)| at), latest };
        Alert { rule: self.name.clone(), subject, firing, evidence }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_rule<Rule>(text: &str, grammar: &str, parse: impl FnOnce(&str, &[&str]) -> Option<Rule>) -> Result<Rule, InvalidSetting> {
    text.split_once('=')
        .filter(|(name, _)| !name.is_empty())
        .and_then(|(name, fields)| parse(name, &fields.split(':').collect::<Vec<_>>()))
        .ok_or_else(|| InvalidSetting::new("alert", format!("`{text}` is no {grammar}")))
}
