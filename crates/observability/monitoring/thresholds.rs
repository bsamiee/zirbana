use core::{cmp::Ordering, fmt, str::FromStr, time::Duration};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::InvalidSetting;
use crate::alerts::{Alert, AlertState, Rule, format_duration, parse_duration};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "storage")]
pub(crate) mod series;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Threshold {
    Limit(Limit),
    Absent { held: Duration },
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    side: Side,
    value: f64,
    held: Duration,
    fresh_for: Duration,
}

impl Eq for Limit {}

impl Limit {
    pub fn new(side: Side, value: f64, held: Duration, fresh_for: Duration) -> Result<Self, InvalidSetting> {
        value.is_finite().then_some(Self { side, value, held, fresh_for }).ok_or_else(|| InvalidSetting::new("limit", format!("is {value}, which orders no sample")))
    }

    fn judge(self, samples: &[(Timestamp, f64)], through: Timestamp) -> (Option<Timestamp>, AlertState) {
        let recent = samples.chunk_by(|(before, _), (after, _)| after.duration_since(*before).unsigned_abs() <= self.fresh_for).next_back().unwrap_or_default();
        let breach = recent.rsplit(|(_, value)| !self.is_breached_by(*value)).next().unwrap_or_default();
        let since = breach.first().map(|(at, _)| *at);
        let latest = recent.last().map(|(at, _)| *at).filter(|at| through.duration_since(*at).unsigned_abs() <= self.fresh_for);
        let has_held = since.zip(latest).is_some_and(|(since, latest)| latest.duration_since(since).unsigned_abs() >= self.held);
        (since, AlertState::decided(has_held, latest.is_none() || breach.len() == recent.len()))
    }

    fn is_breached_by(self, value: f64) -> bool {
        value.partial_cmp(&self.value)
            == Some(match self.side {
                Side::Above => Ordering::Greater,
                Side::Below => Ordering::Less,
            })
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::EnumString)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Side {
    Above,
    Below,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThresholdState {
    pub threshold: Threshold,
    #[cfg_attr(feature = "schema", schemars(with = "Option<(String, f64)>"))]
    pub latest: Option<(Timestamp, f64)>,
}

// --- [METRICS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricRule {
    pub rule: Rule<Threshold>,
    pub metric: String,
    pub reading: Reading = Reading::Value,
    pub except: BTreeMap<String, String> = BTreeMap::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Value,
    Rate,
    Increase,
}

// --- [TEXT]

impl FromStr for Threshold {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            let parts = "`above` or `below` with a limit, a duration and a freshness, or `absent` with a duration";
            InvalidSetting::new("alert", format!("`{text}` is no condition such as `above:0.9:10m:3m` or `absent:5m`: {parts}"))
        };
        let duration = |field: &str| parse_duration(field).ok_or_else(invalid);
        let period = |field: &str| duration(field).and_then(|length| (!length.is_zero()).then_some(length).ok_or_else(invalid));
        match *text.split(':').collect::<Vec<_>>() {
            ["absent", held] => Ok(Self::Absent { held: period(held)? }),
            [side, value, held, fresh_for] => Limit::new(side.parse().map_err(|_| invalid())?, value.parse().map_err(|_| invalid())?, duration(held)?, period(fresh_for)?).map(Self::Limit),
            _ => Err(invalid()),
        }
    }
}

impl fmt::Display for Threshold {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limit(Limit { side, value, held, fresh_for }) => write!(out, "{side}:{value}:{}:{}", format_duration(*held), format_duration(*fresh_for)),
            Self::Absent { held } => write!(out, "absent:{}", format_duration(*held)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Rule<Threshold> {
    pub fn evaluate(&self, subject: BTreeMap<String, String>, samples: impl IntoIterator<Item = (Timestamp, f64)>, through: Timestamp) -> Alert<ThresholdState> {
        self.judge(Reading::Value, subject, samples, through)
    }

    pub(crate) fn judge(&self, reading: Reading, subject: BTreeMap<String, String>, samples: impl IntoIterator<Item = (Timestamp, f64)>, through: Timestamp) -> Alert<ThresholdState> {
        let samples = samples.into_iter().filter(|(at, value)| *at <= through && !value.is_nan()).sorted_by_key(|(at, _)| *at).collect::<Vec<_>>();
        let latest = samples.last().copied();
        let (since, state) = match self.condition {
            Threshold::Limit(limit) if reading == Reading::Increase => Limit { held: Duration::ZERO, ..limit }.judge(&samples, through),
            Threshold::Limit(limit) => limit.judge(&samples, through),
            Threshold::Absent { held } => (latest.map(|(at, _)| at), latest.is_none_or(|(at, _)| at.duration_since(through).unsigned_abs() >= held).into()),
        };
        Alert { rule: self.name.clone(), subject, state, severity: self.severity, since, evidence: ThresholdState { threshold: self.condition, latest } }
    }
}
