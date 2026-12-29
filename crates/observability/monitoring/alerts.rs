use core::{cmp::Ordering, fmt, iter, str::FromStr, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::InvalidSetting;
use crate::timing::{Interval, format_duration, parse_duration};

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

// --- [SCHEDULED_CAPTURES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureSchedule {
    pub anchor: Timestamp,
    pub every: Duration,
    pub within: Duration,
    pub keep: Duration,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CaptureReview {
    pub schedule: CaptureSchedule,
    next: Timestamp,
    pub missed: Option<Timestamp>,
    pub firing: Option<bool>,
}

impl CaptureSchedule {
    pub fn review(self, previous: Option<CaptureReview>, through: Timestamp, runs: impl IntoIterator<Item = (Timestamp, Timestamp)>, complete: bool) -> Result<CaptureReview, InvalidSetting> {
        let interval = Interval::new(self.every)?;
        let slot = |at| interval.start_from(self.anchor, at);
        let following = |at: Timestamp| at.saturating_add(self.every).unwrap_or(Timestamp::MAX);
        let ceiling = |at: Timestamp| {
            let delay = self.anchor.duration_since(at).as_nanos().rem_euclid(self.every.as_nanos().cast_signed());
            Timestamp::from_nanosecond(at.as_nanosecond() + delay).unwrap_or(Timestamp::MAX)
        };
        let prior = previous.filter(|review| review.schedule == self);
        let next = prior.map_or_else(|| ceiling(through), |review| review.next);
        let active = prior.filter(|review| review.firing != Some(false)).and_then(|review| review.missed);
        let mut slots = runs.into_iter().map(|(started, captured)| (slot(started), captured)).collect::<Vec<_>>();
        let latest = slots.iter().map(|&(_, captured)| captured).max();
        let Some(due) = through.checked_sub(self.within).ok().filter(|_| complete && latest.is_none_or(|at| at <= through)).map(slot) else {
            return Ok(CaptureReview { schedule: self, next, missed: active, firing: None });
        };
        slots.sort_unstable_by_key(|&(start, _)| start);
        slots.dedup_by_key(|run| run.0);
        let first = latest.and_then(|at| at.checked_sub(self.keep).ok()).map_or(next, |cutoff| next.max(ceiling(cutoff)));
        let observed = slots.iter().rev().map(|&(start, _)| start).filter(|at| *at <= due).map(Some);
        let missing = iter::successors(Some(due), |at| at.checked_sub(self.every).ok())
            .take_while(|at| *at >= first)
            .zip(observed.chain([None]))
            .find_map(|(expected, found)| (Some(expected) != found).then_some(expected));
        let last = slots.last().map(|&(at, _)| at);
        let outstanding = active.filter(|missed| last.is_none_or(|at| at < *missed));
        let missed = outstanding.or(missing);
        let firing = (missed.is_some() || last.is_some() || due >= next).then_some(missed.is_some());
        Ok(CaptureReview { schedule: self, next: next.max(following(due)), missed: missed.or(active), firing })
    }
}

// --- [THRESHOLDS]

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
