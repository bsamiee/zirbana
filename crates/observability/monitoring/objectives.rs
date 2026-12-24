use core::fmt;
use core::ops::{Range, RangeInclusive};
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeSet;

use jiff::fmt::friendly::SpanPrinter;
use jiff::{Span, SpanRelativeTo, Timestamp};
use serde::Serialize;

use crate::alerts::{Alert, AlertIdentity};
use crate::errors::InvalidSetting;
use crate::probes::{CheckResult, ProbeIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServiceLevelObjective {
    target: f64,
    window: Duration,
    interval: Interval,
    alerts: Vec<AlertRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectiveReport<'probe> {
    pub probe: ProbeIdentity<'probe>,
    pub through: Timestamp,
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlertRule {
    pub name: String,
    pub budget: f64,
    pub short: Duration,
    pub long: Duration,
}

impl FromStr for AlertRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidSetting::new("alert", format!("`{text}` is no name=budget:short-window:long-window, such as page=0.02:5m:1h"));
        let (name, windows) = text.split_once('=').filter(|(name, _)| !name.is_empty()).ok_or_else(refused)?;
        let [budget, short, long] = windows.split(':').collect::<Vec<_>>().try_into().map_err(|_| refused())?;
        let window = |stated: &str| stated.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).map_err(|_| refused());
        Ok(Self { name: name.to_owned(), budget: budget.parse().map_err(|_| refused())?, short: window(short)?, long: window(long)? })
    }
}

impl fmt::Display for AlertRule {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}={}:{}:{}", self.name, self.budget, shown(self.short), shown(self.long)) }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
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
        objective.alerts.iter().try_for_each(|AlertRule { name, budget, short, long }| {
            [interval, *short, *long, window]
                .is_sorted()
                .ok_or_else(|| InvalidSetting::new("alert", format!("{name} has windows {} and {} out of order between {} and {}", shown(*short), shown(*long), shown(interval), shown(window))))?;
            let maximum = f64::from(objective.interval.count(*long)) / (f64::from(objective.interval.count(window)) * objective.error_budget());
            (0.0 < *budget && *budget <= 1.0 && *budget < maximum)
                .ok_or_else(|| InvalidSetting::new("alert", format!("{name} spends {budget} of the budget, where {} spends less than {maximum}", shown(*long))))
        })?;
        let names = objective.alerts.iter().map(|rule| &rule.name).collect::<BTreeSet<_>>();
        (names.len() == objective.alerts.len()).ok_or_else(|| InvalidSetting::new("alert", "names more than one rule alike"))?;
        Ok(objective)
    }

    #[must_use]
    pub const fn window(&self) -> Duration { self.window }

    #[must_use]
    pub fn range(&self, through: Timestamp) -> RangeInclusive<Timestamp> {
        let end = self.interval.index(through) * self.interval.nanos();
        let start = end - i128::from(self.interval.count(self.window)) * self.interval.nanos();
        let time = |nanos| Timestamp::from_nanosecond(nanos).unwrap_or(Timestamp::MIN);
        time(start)..=time(end - 1)
    }

    pub fn evaluate<'probe>(&self, probe: ProbeIdentity<'probe>, results: impl IntoIterator<Item = CheckResult>, through: Timestamp) -> ObjectiveReport<'probe> {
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
                let (long, short) = (recent(rule.long), recent(rule.short));
                let limit = rule.budget * (f64::from(intervals) / f64::from(long.expected));
                let firing = match [long, short].map(|window| window.meets(limit.mul_add(-self.error_budget(), 1.0))) {
                    [Some(false), Some(false)] => Some(true),
                    [Some(true), _] | [_, Some(true)] => Some(false),
                    _ => None,
                };
                AlertState { rule: rule.clone(), limit, burn_rate: self.burn_rate(long).min(self.burn_rate(short)), long, short, firing }
            })
            .collect();
        let measured = recent(self.window);
        ObjectiveReport {
            probe,
            through,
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

    fn burn_rate(&self, measured: Availability) -> f64 { f64::from(measured.failed) / (f64::from(measured.expected) * self.error_budget()) }

    fn error_budget(&self) -> f64 { 1.0 - self.target }
}

impl ObjectiveReport<'_> {
    pub fn alerts(&self) -> impl Iterator<Item = Alert<&Self>> {
        self.alerts.iter().map(move |state| Alert { identity: AlertIdentity { rule: state.rule.name.clone(), subject: self.probe.into() }, firing: state.firing, evidence: self })
    }
}

impl Availability {
    #[must_use]
    pub const fn unobserved(self) -> u32 { self.expected.saturating_sub(self.available.saturating_add(self.failed)) }

    fn ratio(self) -> Option<f64> {
        let observed = self.available + self.failed;
        (observed != 0).then(|| f64::from(self.available) / f64::from(observed))
    }

    fn meets(self, floor: f64) -> Option<bool> {
        let [proven, possible] = [self.available, self.expected - self.failed].map(|count| f64::from(count) / f64::from(self.expected) >= floor);
        (proven == possible).then_some(proven)
    }
}

// --- [PRESENTATION]

pub(crate) fn shown(length: Duration) -> String { SpanPrinter::new().unsigned_duration_to_string(&length) }

impl fmt::Display for ObjectiveReport<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let decided = |state, held, missed| match state {
            Some(true) => held,
            Some(false) => missed,
            None => "undetermined",
        };
        let met = decided(self.met, "met", "missed");
        writeln!(out, "{} through {} · objective {:.3}% {met} over {}", self.probe, self.through, 100.0 * self.target, shown(self.window))?;
        writeln!(out, "{} available, {} failed, {} unobserved", self.measured.available, self.measured.failed, self.measured.unobserved())?;
        self.availability.iter().try_for_each(|availability| writeln!(out, "Availability {:.3}%", 100.0 * availability))?;
        self.outages.iter().try_for_each(|outage| {
            write!(out, "Outage from {}", outage.began)?;
            outage.recovered.iter().try_for_each(|recovered| write!(out, " through {recovered}"))?;
            outage.causes.iter().try_for_each(|cause| write!(out, " · {cause}"))?;
            writeln!(out)
        })?;
        self.alerts.iter().try_for_each(|AlertState { rule, burn_rate, firing, .. }| {
            writeln!(out, "Alert {} over {} and {} · {} · burn {burn_rate:.2}×", rule.name, shown(rule.short), shown(rule.long), decided(*firing, "firing", "clear"))
        })
    }
}
