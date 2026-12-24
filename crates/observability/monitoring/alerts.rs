use core::fmt;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{Span, SpanRelativeTo, Timestamp};
use serde::{Deserialize, Serialize};
#[cfg(feature = "storage")]
use zirbana_telemetry::storage::{Sample, StoredSeries};

use crate::errors::InvalidSetting;
use crate::objectives::{Availability, ObjectiveReport, ServiceLevelObjective, shown};
use crate::probes::ProbeIdentity;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AlertIdentity {
    pub rule: String,
    pub subject: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alert<Evidence> {
    pub identity: AlertIdentity,
    pub firing: Option<bool>,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BurnRateRule {
    pub name: String,
    pub budget: f64,
    pub short: Duration,
    pub long: Duration,
}

impl FromStr for BurnRateRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidSetting::new("alert", format!("`{text}` is no name=budget:short-window:long-window, such as page=0.02:5m:1h"));
        let (name, windows) = text.split_once('=').filter(|(name, _)| !name.is_empty()).ok_or_else(refused)?;
        let [budget, short, long] = windows.split(':').collect::<Vec<_>>().try_into().map_err(|_| refused())?;
        let window = |stated: &str| stated.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).map_err(|_| refused());
        Ok(Self { name: name.to_owned(), budget: budget.parse().map_err(|_| refused())?, short: window(short)?, long: window(long)? })
    }
}

impl fmt::Display for BurnRateRule {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}={}:{}:{}", self.name, self.budget, shown(self.short), shown(self.long)) }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BurnRateState {
    pub rule: BurnRateRule,
    pub limit: f64,
    pub burn_rate: f64,
    pub long: Availability,
    pub short: Availability,
    pub firing: Option<bool>,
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
    Above(f64),
    Below(f64),
    Absent,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThresholdState {
    pub rule: ThresholdRule,
    pub since: Option<Timestamp>,
    pub latest: Option<(Timestamp, f64)>,
}

impl From<ProbeIdentity<'_>> for BTreeMap<String, String> {
    fn from(ProbeIdentity { namespace, environment, name, location }: ProbeIdentity<'_>) -> Self {
        [("namespace", namespace), ("environment", environment), ("name", name), ("location", location)].map(|(key, value)| (key.to_owned(), value.to_owned())).into()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BURN_RATES]

impl BurnRateRule {
    pub(crate) fn evaluate(&self, objective: &ServiceLevelObjective, intervals: u32, recent: impl Fn(Duration) -> Availability) -> BurnRateState {
        let (long, short) = (recent(self.long), recent(self.short));
        let limit = self.budget * (f64::from(intervals) / f64::from(long.expected));
        let firing = match [long, short].map(|window| window.meets(limit.mul_add(-objective.error_budget(), 1.0))) {
            [Some(false), Some(false)] => Some(true),
            [Some(true), _] | [_, Some(true)] => Some(false),
            _ => None,
        };
        BurnRateState { rule: self.clone(), limit, burn_rate: objective.burn_rate(long).min(objective.burn_rate(short)), long, short, firing }
    }
}

impl ObjectiveReport<'_> {
    pub fn rules(&self) -> impl Iterator<Item = &str> { self.alerts.iter().map(|state| state.rule.name.as_str()) }

    pub fn alerts(&self) -> impl Iterator<Item = Alert<&Self>> {
        self.alerts.iter().map(move |state| Alert { identity: AlertIdentity { rule: state.rule.name.clone(), subject: self.probe.into() }, firing: state.firing, evidence: self })
    }
}

// --- [THRESHOLDS]

impl ThresholdRule {
    pub fn evaluate(&self, subject: BTreeMap<String, String>, samples: impl IntoIterator<Item = (Timestamp, f64)>, through: Timestamp) -> Alert<ThresholdState> {
        let mut samples = samples.into_iter().filter(|(at, _)| *at <= through).collect::<Vec<_>>();
        samples.sort_unstable_by_key(|(at, _)| *at);
        let latest = samples.last().copied();
        let run = |breaches: &dyn Fn(f64) -> bool| samples.iter().rev().take_while(|(_, value)| breaches(*value)).last().copied();
        let (began, otherwise) = match self.bound {
            Bound::Above(limit) => (run(&|value| value > limit), latest.map(|_| false)),
            Bound::Below(limit) => (run(&|value| value < limit), latest.map(|_| false)),
            Bound::Absent => (latest, Some(true)),
        };
        let since = began.map(|(at, _)| at);
        let firing = since.map_or(otherwise, |at| Some(through.duration_since(at).unsigned_abs() >= self.held));
        Alert { identity: AlertIdentity { rule: self.name.clone(), subject }, firing, evidence: ThresholdState { rule: self.clone(), since, latest } }
    }

    #[cfg(feature = "storage")]
    #[must_use]
    pub fn evaluate_series(&self, series: &StoredSeries, read: impl Fn(&Sample) -> Option<f64>, through: Timestamp) -> Alert<ThresholdState> {
        let labels = series.resource.iter().chain(&series.attributes).map(|(key, value)| (key.clone(), value.as_str().map_or_else(|| value.to_string(), str::to_owned)));
        let subject = core::iter::once(("metric".to_owned(), series.name.clone())).chain(labels).collect();
        self.evaluate(subject, series.samples.iter().filter_map(|sample| Some((sample.at, read(sample)?))), through)
    }
}
