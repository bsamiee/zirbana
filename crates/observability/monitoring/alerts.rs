use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{Span, SpanRelativeTo, Timestamp};
use serde::{Deserialize, Serialize};

use crate::probes::{InvalidSetting, shown};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AlertIdentity {
    pub definition: String,
    pub rule: String,
    pub subject: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alert<Evidence> {
    pub rule: String,
    pub subject: BTreeMap<String, String>,
    pub firing: Option<bool>,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThresholdRule {
    pub name: String,
    pub bound: Bound,
    pub held: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bound {
    Above { limit: f64, fresh_for: Duration },
    Below { limit: f64, fresh_for: Duration },
    Absent,
}

impl FromStr for ThresholdRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let grammar = "name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held, such as queue=above:1000:10m:3m";
        rule(text, grammar, |name, stated| {
            let finite = |limit: &str| limit.parse::<f64>().ok().filter(|limit| limit.is_finite());
            let (bound, held) = match *stated {
                ["above", limit, held, fresh_for] => (Bound::Above { limit: finite(limit)?, fresh_for: duration(fresh_for)? }, held),
                ["below", limit, held, fresh_for] => (Bound::Below { limit: finite(limit)?, fresh_for: duration(fresh_for)? }, held),
                ["absent", held] => (Bound::Absent, held),
                _ => None?,
            };
            Some(Self { name, bound, held: duration(held)? })
        })
    }
}

impl fmt::Display for ThresholdRule {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, held) = (&self.name, shown(self.held));
        match self.bound {
            Bound::Above { limit, fresh_for } => write!(out, "{name}=above:{limit}:{held}:{}", shown(fresh_for)),
            Bound::Below { limit, fresh_for } => write!(out, "{name}=below:{limit}:{held}:{}", shown(fresh_for)),
            Bound::Absent => write!(out, "{name}=absent:{held}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThresholdState {
    pub rule: ThresholdRule,
    pub since: Option<Timestamp>,
    pub latest: Option<(Timestamp, f64)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn rule<Rule>(text: &str, grammar: &str, read: impl FnOnce(String, &[&str]) -> Option<Rule>) -> Result<Rule, InvalidSetting> {
    let stated = text.split_once('=').filter(|(name, _)| !name.is_empty());
    let rule = stated.and_then(|(name, settings)| read(name.to_owned(), &settings.split(':').collect::<Vec<_>>()));
    rule.ok_or_else(|| InvalidSetting::new("alert", format!("`{text}` is no {grammar}")))
}

pub(crate) fn duration(stated: &str) -> Option<Duration> { stated.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).ok() }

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
            let run = samples.rsplit(|(_, value)| value.partial_cmp(&limit) != Some(side)).next().unwrap_or_default();
            let firing = match run {
                [] => Some(false),
                [(began, _), ..] if latest.is_some_and(|(last, _)| last.duration_since(*began).unsigned_abs() >= self.held) => Some(true),
                _ => (run.len() < samples.len()).then_some(false),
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
