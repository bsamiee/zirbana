use core::fmt;
use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use jiff::fmt::friendly::SpanPrinter;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::alerts::{BurnRateRule, BurnRateState};
use crate::errors::InvalidSetting;
use crate::probes::{CheckResult, ProbeIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServiceLevelObjective {
    target: Decimal,
    window: Duration,
    interval: Interval,
    alerts: Vec<BurnRateRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectiveReport<'probe> {
    pub probe: ProbeIdentity<'probe>,
    pub through: Timestamp,
    #[serde(with = "rust_decimal::serde::float")]
    pub target: Decimal,
    pub window: Duration,
    pub interval: Duration,
    pub measured: Availability,
    #[serde(with = "rust_decimal::serde::float_option")]
    pub availability: Option<Decimal>,
    pub met: Option<bool>,
    #[serde(with = "rust_decimal::serde::float")]
    pub budget_consumed: Decimal,
    pub outages: Vec<Outage>,
    pub alerts: Vec<BurnRateState>,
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

#[derive(Debug, Clone, Copy)]
pub(crate) struct Interval(Duration);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INTERVALS]

impl Interval {
    pub(crate) fn new(length: Duration) -> Result<Self, InvalidSetting> { (!length.is_zero()).then_some(Self(length)).ok_or(InvalidSetting::new("interval", "is zero")) }

    const fn nanos(self) -> i128 { self.0.as_nanos().cast_signed() }

    pub(crate) fn index(self, time: Timestamp) -> i128 { time.as_nanosecond().div_euclid(self.nanos()) }

    pub(crate) fn start(self, index: i128) -> Timestamp { Timestamp::from_nanosecond(index * self.nanos()).unwrap_or(Timestamp::MIN) }

    fn count(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }
}

// --- [EVALUATION]

impl ServiceLevelObjective {
    pub fn new(target: Decimal, window: Duration, interval: Duration, alerts: impl IntoIterator<Item = BurnRateRule>) -> Result<Self, InvalidSetting> {
        let objective = Self { target, window, interval: Interval::new(interval)?, alerts: alerts.into_iter().collect() };
        (Decimal::ZERO < target && target < Decimal::ONE).ok_or_else(|| InvalidSetting::new("target", format!("is {target}, outside zero to one")))?;
        (1..u32::MAX).contains(&objective.interval.count(window)).ok_or_else(|| InvalidSetting::new("window", format!("holds no check or more than {}", u32::MAX - 1)))?;
        objective.alerts.iter().try_for_each(|BurnRateRule { name, budget, short, long }| {
            [interval, *short, *long, window]
                .is_sorted()
                .ok_or_else(|| InvalidSetting::new("alert", format!("{name} has windows {} and {} out of order between {} and {}", shown(*short), shown(*long), shown(interval), shown(window))))?;
            (Decimal::ZERO < *budget && *budget <= Decimal::ONE && objective.errors(*budget) < objective.interval.count(*long).into())
                .ok_or_else(|| InvalidSetting::new("alert", format!("{name} spends {budget} of the budget, more than {} can spend", shown(*long))))
        })?;
        let names = objective.alerts.iter().map(|rule| &rule.name).collect::<BTreeSet<_>>();
        (names.len() == objective.alerts.len()).ok_or_else(|| InvalidSetting::new("alert", "names more than one rule alike"))?;
        Ok(objective)
    }

    #[must_use]
    pub const fn window(&self) -> Duration { self.window }

    #[must_use]
    pub fn range(&self, through: Timestamp) -> Range<Timestamp> {
        let end = self.interval.index(through);
        self.interval.start(end - i128::from(self.interval.count(self.window)))..self.interval.start(end)
    }

    pub fn evaluate<'probe>(&self, probe: ProbeIdentity<'probe>, results: impl IntoIterator<Item = CheckResult>, through: Timestamp) -> ObjectiveReport<'probe> {
        let intervals = self.interval.count(self.window);
        let origin = self.interval.index(through) - i128::from(intervals);
        let mut results = results
            .into_iter()
            .filter_map(|CheckResult { started, failure, .. }| Some((u32::try_from(self.interval.index(started) - origin).ok().filter(|index| *index < intervals)?, started, failure)))
            .collect::<Vec<_>>();
        results.sort_by_key(|(index, started, failure)| (*index, failure.is_none(), *started));
        results.dedup_by_key(|(index, ..)| *index);
        let count = |checks: &[(u32, Timestamp, Option<String>)], is_failed| checks.iter().map(|(.., failure)| u32::from(failure.is_some() == is_failed)).sum::<u32>();
        let recent = |window| {
            let expected = self.interval.count(window);
            let (_, checks) = results.split_at(results.partition_point(|(index, ..)| *index < intervals - expected));
            Availability { expected, available: count(checks, false), failed: count(checks, true) }
        };
        let outages = results
            .split_inclusive(|(.., failure)| failure.is_none())
            .filter_map(|run| {
                let (start, began, _) = run.first().filter(|(.., failure)| failure.is_some())?;
                let recovery = run.last().filter(|(.., failure)| failure.is_none());
                Some(Outage {
                    began: *began,
                    recovered: recovery.map(|(_, started, _)| *started),
                    measured: Availability { expected: recovery.map_or(intervals, |(index, ..)| *index) - start, available: 0, failed: count(run, true) },
                    causes: run.iter().filter_map(|(.., failure)| failure.clone()).collect(),
                })
            })
            .collect();
        let alerts = self.alerts.iter().map(|rule| rule.evaluate(self, recent)).collect();
        let measured = recent(self.window);
        ObjectiveReport {
            probe,
            through,
            target: self.target,
            window: self.window,
            interval: self.interval.0,
            measured,
            availability: Decimal::from(measured.available).checked_div(Decimal::from(measured.available + measured.failed)),
            met: measured.within(self.errors(Decimal::ONE)),
            budget_consumed: self.burn_rate(measured),
            outages,
            alerts,
        }
    }

    pub(crate) fn burn_rate(&self, measured: Availability) -> Decimal { Decimal::from(measured.failed) / (Decimal::from(measured.expected) * self.error_budget()) }

    pub(crate) fn errors(&self, share: Decimal) -> Decimal { share * self.error_budget() * Decimal::from(self.interval.count(self.window)) }

    pub(crate) fn error_budget(&self) -> Decimal { Decimal::ONE - self.target }
}

impl Availability {
    #[must_use]
    pub const fn unobserved(self) -> u32 { self.expected.saturating_sub(self.available.saturating_add(self.failed)) }

    pub(crate) fn within(self, errors: Decimal) -> Option<bool> {
        let [proven, possible] = [self.expected - self.available, self.failed].map(|failed| Decimal::from(failed) <= errors);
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
        writeln!(out, "{} through {} · objective {}% {met} over {}", self.probe, self.through, (Decimal::ONE_HUNDRED * self.target).normalize(), shown(self.window))?;
        writeln!(out, "{} available, {} failed, {} unobserved", self.measured.available, self.measured.failed, self.measured.unobserved())?;
        self.availability.iter().try_for_each(|availability| writeln!(out, "Availability {:.3}%", Decimal::ONE_HUNDRED * availability))?;
        self.outages.iter().try_for_each(|outage| {
            write!(out, "Outage from {}", outage.began)?;
            outage.recovered.iter().try_for_each(|recovered| write!(out, " through {recovered}"))?;
            outage.causes.iter().try_for_each(|cause| write!(out, " · {cause}"))?;
            writeln!(out)
        })?;
        self.alerts.iter().try_for_each(|BurnRateState { rule, burn_rate, firing, .. }| {
            writeln!(out, "Alert {} over {} and {} · {} · burn {burn_rate:.2}×", rule.name, shown(rule.short), shown(rule.long), decided(*firing, "firing", "clear"))
        })
    }
}
