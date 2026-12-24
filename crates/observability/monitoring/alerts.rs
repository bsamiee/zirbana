use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
#[cfg(feature = "storage")]
use zirbana_telemetry::storage::{Sample, StoredSeries};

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
    pub through: Timestamp,
    pub since: Option<Timestamp>,
    pub latest: Option<(Timestamp, f64)>,
}

#[cfg(feature = "storage")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    Value,
    Rate,
}

impl From<ProbeIdentity<'_>> for BTreeMap<String, String> {
    fn from(ProbeIdentity { namespace, environment, name, location }: ProbeIdentity<'_>) -> Self {
        [("namespace", namespace), ("environment", environment), ("name", name), ("location", location)].map(|(key, value)| (key.to_owned(), value.to_owned())).into()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ThresholdRule {
    pub fn evaluate(&self, subject: BTreeMap<String, String>, samples: impl IntoIterator<Item = (Timestamp, f64)>, through: Timestamp) -> Alert<ThresholdState> {
        let mut samples = samples.into_iter().filter(|(at, _)| *at <= through).collect::<Vec<_>>();
        samples.sort_unstable_by_key(|(at, _)| *at);
        let breaches = |value| match self.bound {
            Bound::Above(limit) => value > limit,
            Bound::Below(limit) => value < limit,
            Bound::Absent => false,
        };
        let latest = samples.last().copied();
        let since = match self.bound {
            Bound::Above(_) | Bound::Below(_) => samples.iter().rev().take_while(|(_, value)| breaches(*value)).last().map(|(at, _)| *at),
            Bound::Absent => latest.map(|(at, _)| at),
        };
        let lasted = |began| through.duration_since(began).unsigned_abs() >= self.held;
        let firing = match self.bound {
            Bound::Above(_) | Bound::Below(_) => latest.map(|_| since.is_some_and(lasted)),
            Bound::Absent => Some(since.is_none_or(lasted)),
        };
        Alert { identity: AlertIdentity { rule: self.name.clone(), subject }, firing, evidence: ThresholdState { rule: self.clone(), through, since, latest } }
    }
}

#[cfg(feature = "storage")]
impl ThresholdRule {
    #[must_use]
    pub fn evaluate_series(&self, series: &StoredSeries, measure: Measure, through: Timestamp) -> Alert<ThresholdState> {
        let labels = series.resource.iter().chain(&series.attributes).map(|(key, value)| (key.clone(), value.as_str().map_or_else(|| value.to_string(), str::to_owned)));
        let samples = series.samples.iter().filter_map(|Sample { at, value, rate }| {
            let read = match measure {
                Measure::Value => value,
                Measure::Rate => rate,
            };
            Some((*at, (*read)?))
        });
        self.evaluate(core::iter::once(("metric".to_owned(), series.name.clone())).chain(labels).collect(), samples, through)
    }
}
