use core::ops::{Range, RangeInclusive};
use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::Serialize;

use crate::errors::InvalidSetting;
use crate::probes::CheckResult;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServiceLevelObjective {
    target: f64,
    window: Duration,
    interval: Interval,
    alerts: Vec<AlertRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectiveReport {
    pub target: f64,
    pub window: Duration,
    pub interval: Duration,
    pub measured: Availability,
    pub availability: Option<f64>,
    pub met: Option<bool>,
    pub budget_consumed: f64,
    pub outages: Vec<Outage>,
    pub alerts: Vec<AlertState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Availability {
    pub expected: u32,
    pub available: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outage {
    pub began: Timestamp,
    pub recovered: Option<Timestamp>,
    pub measured: Availability,
    pub causes: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AlertRule {
    pub budget: f64,
    pub long: Duration,
    pub short: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AlertState {
    pub rule: AlertRule,
    pub limit: f64,
    pub burn_rate: f64,
    pub long: Availability,
    pub short: Availability,
    pub firing: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Interval(Duration);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INTERVALS]

impl Interval {
    pub(crate) fn new(length: Duration) -> Result<Self, InvalidSetting> { (!length.is_zero()).then_some(Self(length)).ok_or(InvalidSetting::new("interval", "is zero")) }

    const fn nanos(self) -> i128 { self.0.as_nanos().cast_signed() }

    pub(crate) fn index(self, time: Timestamp) -> i128 { time.as_nanosecond().div_euclid(self.nanos()) }

    pub(crate) fn remaining(self, time: Timestamp) -> Duration { Duration::from_nanos_u128((self.nanos() - time.as_nanosecond().rem_euclid(self.nanos())).unsigned_abs()) }

    fn count(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }
}

// --- [EVALUATION]

impl ServiceLevelObjective {
    pub fn new(target: f64, window: Duration, interval: Duration, alerts: impl IntoIterator<Item = AlertRule>) -> Result<Self, InvalidSetting> {
        let objective = Self { target, window, interval: Interval::new(interval)?, alerts: alerts.into_iter().collect() };
        (0.0 < target && target < 1.0).ok_or_else(|| InvalidSetting::new("target", format!("is {target}, outside zero to one")))?;
        (1..u32::MAX).contains(&objective.interval.count(window)).ok_or_else(|| InvalidSetting::new("window", format!("holds no check or more than {}", u32::MAX - 1)))?;
        objective.alerts.iter().try_for_each(|rule @ AlertRule { budget, short, long }| {
            [interval, *short, *long, window]
                .is_sorted()
                .ok_or_else(|| InvalidSetting::new("alert", format!("has windows {short:?} and {long:?} out of order between {interval:?} and {window:?}")))?;
            let share = objective.max_budget_share(rule);
            (0.0 < *budget && *budget <= 1.0 && *budget < share).ok_or_else(|| InvalidSetting::new("alert", format!("spends {budget} of the budget, where {long:?} spends less than {share}")))
        })?;
        Ok(objective)
    }

    #[must_use]
    pub fn range(&self, through: Timestamp) -> RangeInclusive<Timestamp> { through.saturating_sub(self.window.saturating_add(self.interval.0)).unwrap_or(Timestamp::MIN)..=through }

    pub fn evaluate(&self, results: impl IntoIterator<Item = CheckResult>, through: Timestamp) -> ObjectiveReport {
        let intervals = self.interval.count(self.window);
        let origin = self.interval.index(through) - i128::from(intervals);
        let mut results = results
            .into_iter()
            .filter_map(|result| u32::try_from(self.interval.index(result.started) - origin).ok().filter(|index| *index < intervals).map(|index| (index, result)))
            .collect::<Vec<_>>();
        results.sort_unstable_by(|(left_index, left), (right_index, right)| {
            (left_index, left.failure.is_none(), left.started, left.failure.as_deref()).cmp(&(right_index, right.failure.is_none(), right.started, right.failure.as_deref()))
        });
        results.dedup_by_key(|(index, _)| *index);
        let measure = |range: Range<u32>| {
            let edge = |bound| results.partition_point(|(index, _)| *index < bound);
            let within = results.get(edge(range.start)..edge(range.end)).unwrap_or_default();
            let count = |available| within.iter().map(|(_, result)| u32::from(result.failure.is_none() == available)).sum();
            Availability { expected: range.end - range.start, available: count(true), failed: count(false) }
        };
        let recent = |window| measure(intervals - self.interval.count(window)..intervals);
        let outages = results
            .split_inclusive(|(_, result)| result.failure.is_none())
            .filter_map(|run| {
                let (start, first) = run.first().filter(|(_, result)| result.failure.is_some())?;
                let recovery = run.last().filter(|(_, result)| result.failure.is_none());
                Some(Outage {
                    began: first.started,
                    recovered: recovery.map(|(_, result)| result.started),
                    measured: measure(*start..recovery.map_or(intervals, |(index, _)| *index)),
                    causes: run.iter().filter_map(|(_, result)| result.failure.clone()).collect(),
                })
            })
            .collect();
        let alerts = self
            .alerts
            .iter()
            .map(|rule| {
                let (long, short, max_budget_share) = (recent(rule.long), recent(rule.short), self.max_budget_share(rule));
                let firing = match [long, short].map(|window| window.meets(1.0 - rule.budget / max_budget_share)) {
                    [Some(false), Some(false)] => Some(true),
                    [Some(true), _] | [_, Some(true)] => Some(false),
                    _ => None,
                };
                AlertState { rule: *rule, limit: rule.budget / (max_budget_share * (1.0 - self.target)), burn_rate: self.burn_rate(long).min(self.burn_rate(short)), long, short, firing }
            })
            .collect();
        let measured = recent(self.window);
        ObjectiveReport {
            target: self.target,
            window: self.window,
            interval: self.interval.0,
            measured,
            availability: measured.ratio(),
            met: measured.meets(self.target),
            budget_consumed: self.burn_rate(measured),
            outages,
            alerts,
        }
    }

    fn burn_rate(&self, measured: Availability) -> f64 { f64::from(measured.failed) / (f64::from(measured.expected) * (1.0 - self.target)) }

    fn max_budget_share(&self, rule: &AlertRule) -> f64 { f64::from(self.interval.count(rule.long)) / (f64::from(self.interval.count(self.window)) * (1.0 - self.target)) }
}

impl Availability {
    fn ratio(self) -> Option<f64> {
        let observed = self.available + self.failed;
        (observed != 0).then(|| f64::from(self.available) / f64::from(observed))
    }

    fn meets(self, floor: f64) -> Option<bool> {
        let [proven, possible] = [self.available, self.expected - self.failed].map(|count| f64::from(count) / f64::from(self.expected) >= floor);
        (proven == possible).then_some(proven)
    }
}
