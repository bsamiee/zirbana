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
    name: String,
    target: Decimal,
    pub(crate) window: Duration,
    interval: Interval,
    alerts: Vec<BurnRateRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectiveReport<'probe> {
    pub probe: ProbeIdentity<'probe>,
    pub objective: String,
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
    pub available: u32,
    pub failed: u32,
    pub unobserved: u32,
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

    fn start(self, time: Timestamp) -> Timestamp {
        let length = self.0.as_nanos().cast_signed();
        Timestamp::from_nanosecond(time.as_nanosecond().div_euclid(length) * length).unwrap_or(Timestamp::MIN)
    }

    pub(crate) fn rest(self, started: Timestamp, now: Timestamp) -> Option<Duration> {
        let current = self.start(now);
        (self.start(started) == current).then(|| self.0.saturating_sub(now.duration_since(current).unsigned_abs()))
    }

    fn count(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }
}

// --- [EVALUATION]

impl ServiceLevelObjective {
    pub fn new(name: String, target: Decimal, window: Duration, interval: Duration, alerts: impl IntoIterator<Item = BurnRateRule>) -> Result<Self, InvalidSetting> {
        let objective = Self { name, target, window, interval: Interval::new(interval)?, alerts: alerts.into_iter().collect() };
        (Decimal::ZERO < target && target < Decimal::ONE).ok_or_else(|| InvalidSetting::new("target", format!("is {target}, outside zero to one")))?;
        (1..u32::MAX).contains(&objective.interval.count(window)).ok_or_else(|| InvalidSetting::new("window", format!("holds no check or more than {}", u32::MAX - 1)))?;
        objective.alerts.iter().try_for_each(|BurnRateRule { name: rule, budget, short, long }| {
            [interval, *short, *long, window]
                .is_sorted()
                .ok_or_else(|| InvalidSetting::new("alert", format!("{rule} has windows {} and {} out of order between {} and {}", shown(*short), shown(*long), shown(interval), shown(window))))?;
            (Decimal::ZERO < *budget && *budget <= Decimal::ONE && objective.errors(*budget) < objective.interval.count(*long).into())
                .ok_or_else(|| InvalidSetting::new("alert", format!("{rule} spends {budget} of the budget, more than {} can spend", shown(*long))))
        })?;
        let names = objective.alerts.iter().map(|rule| &rule.name).collect::<BTreeSet<_>>();
        (names.len() == objective.alerts.len()).ok_or_else(|| InvalidSetting::new("alert", "names more than one rule alike"))?;
        Ok(objective)
    }

    #[must_use]
    pub fn range(&self, through: Timestamp) -> Range<Timestamp> {
        let end = self.interval.start(through);
        end.saturating_sub(self.window).unwrap_or(Timestamp::MIN)..end
    }

    pub fn evaluate<'probe>(&self, probe: ProbeIdentity<'probe>, results: impl IntoIterator<Item = CheckResult>, through: Timestamp) -> ObjectiveReport<'probe> {
        let range = self.range(through);
        let mut checks = results.into_iter().map(|check| (self.interval.start(check.started), check)).filter(|(slot, _)| range.contains(slot)).collect::<Vec<_>>();
        checks.sort_by_key(|(slot, check)| (*slot, check.failure.is_none(), check.started));
        checks.dedup_by_key(|(slot, _)| *slot);
        let measure = |until: Timestamp, length: Duration| {
            let position = |time| checks.partition_point(|(slot, _)| *slot < time);
            let held = checks.get(position(until.saturating_sub(length).unwrap_or(Timestamp::MIN))..position(until)).unwrap_or_default();
            let [available, failed] = [false, true].map(|is_failed| held.iter().map(|(_, check)| u32::from(check.failure.is_some() == is_failed)).sum::<u32>());
            Availability { available, failed, unobserved: self.interval.count(length).saturating_sub(available + failed) }
        };
        let outages = checks
            .split_inclusive(|(_, check)| check.failure.is_none())
            .filter_map(|run| {
                let (slot, first) = run.first().filter(|(_, check)| check.failure.is_some())?;
                let recovery = run.last().filter(|(_, check)| check.failure.is_none());
                let until = recovery.map_or(range.end, |(at, _)| *at);
                Some(Outage {
                    began: first.started,
                    recovered: recovery.map(|(_, check)| check.started),
                    measured: measure(until, until.duration_since(*slot).unsigned_abs()),
                    causes: run.iter().filter_map(|(_, check)| check.failure.clone()).collect(),
                })
            })
            .collect();
        let alerts = self.alerts.iter().map(|rule| rule.evaluate(self, |window| measure(range.end, window))).collect();
        let measured = measure(range.end, self.window);
        ObjectiveReport {
            probe,
            objective: self.name.clone(),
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

    pub(crate) fn burn_rate(&self, measured: Availability) -> Decimal { Decimal::from(measured.failed) / (Decimal::from(measured.expected()) * self.error_budget()) }

    pub(crate) fn errors(&self, share: Decimal) -> Decimal { share * self.error_budget() * Decimal::from(self.interval.count(self.window)) }

    pub(crate) fn error_budget(&self) -> Decimal { Decimal::ONE - self.target }
}

impl Availability {
    #[must_use]
    pub const fn expected(self) -> u32 { self.available + self.failed + self.unobserved }

    pub(crate) fn within(self, errors: Decimal) -> Option<bool> {
        let [proven, possible] = [self.failed + self.unobserved, self.failed].map(|failed| Decimal::from(failed) <= errors);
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
        writeln!(out, "{} through {} · objective {} of {}% {met} over {}", self.probe, self.through, self.objective, (Decimal::ONE_HUNDRED * self.target).normalize(), shown(self.window))?;
        writeln!(out, "{} available, {} failed, {} unobserved", self.measured.available, self.measured.failed, self.measured.unobserved)?;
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
