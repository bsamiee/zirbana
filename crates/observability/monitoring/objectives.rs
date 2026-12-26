use core::{fmt, ops::Range, str::FromStr, time::Duration};
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::InvalidSetting;
use crate::alerts::{Alert, parse_rule};
use crate::probes::{CheckResult, ProbeIdentity};
use crate::timing::{Interval, format_duration, parse_duration};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceLevelObjective {
    name: String,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    target: Decimal,
    pub(crate) window: Duration,
    interval: Interval,
    #[serde(skip)]
    alerts: Vec<BurnRateRule>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[display("{name}={budget}:{}:{}", format_duration(*short), format_duration(*long))]
pub struct BurnRateRule {
    pub name: String,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub budget: Decimal,
    pub short: Duration,
    pub long: Duration,
}

impl FromStr for BurnRateRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse_rule(text, "name=budget:short-window:long-window, such as page=0.02:5m:1h", |name, fields| {
            let &[budget, short, long] = fields.as_array()?;
            Some(Self { name: name.to_owned(), budget: budget.parse().ok()?, short: parse_duration(short)?, long: parse_duration(long)? })
        })
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectiveReport<'stated> {
    pub probe: ProbeIdentity<'stated>,
    pub objective: &'stated ServiceLevelObjective,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    pub measured: Availability,
    #[serde(serialize_with = "rust_decimal::serde::float_option::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<f64>"))]
    pub availability: Option<Decimal>,
    pub met: Option<bool>,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub budget_consumed: Decimal,
    pub outages: Vec<Outage>,
    pub alerts: Vec<BurnRateState>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BurnRateState {
    pub rule: BurnRateRule,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub limit: Decimal,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub burn_rate: Decimal,
    pub long: Availability,
    pub short: Availability,
    pub firing: Option<bool>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Availability {
    pub available: u32,
    pub failed: u32,
    pub unobserved: u32,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outage {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub began: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub recovered: Option<Timestamp>,
    pub measured: Availability,
    pub causes: BTreeSet<String>,
}

// --- [EVALUATION]

impl ServiceLevelObjective {
    pub fn new(name: String, target: Decimal, window: Duration, interval: Duration, alerts: impl IntoIterator<Item = BurnRateRule>) -> Result<Self, InvalidSetting> {
        let objective = Self { name, target, window, interval: Interval::new(interval)?, alerts: alerts.into_iter().collect() };
        (Decimal::ZERO < target && target < Decimal::ONE).ok_or_else(|| InvalidSetting::new("target", format!("is {target}, outside zero to one")))?;
        (1..u32::MAX).contains(&objective.interval.count(window)).ok_or_else(|| InvalidSetting::new("window", format!("holds no check or more than {}", u32::MAX - 1)))?;
        objective.alerts.iter().try_for_each(|BurnRateRule { name: rule, budget, short, long }| {
            [interval, *short, *long, window].is_sorted().ok_or_else(|| {
                let [short, long, interval, window] = [*short, *long, interval, window].map(format_duration);
                InvalidSetting::new("alert", format!("{rule} has windows {short} and {long} out of order between {interval} and {window}"))
            })?;
            (Decimal::ZERO < *budget && *budget <= Decimal::ONE && objective.allowed_failures(*budget) < objective.interval.count(*long).into())
                .ok_or_else(|| InvalidSetting::new("alert", format!("{rule} spends {budget} of the budget, more than {} can spend", format_duration(*long))))
        })?;
        objective.alerts.iter().map(|rule| &rule.name).all_unique().ok_or_else(|| InvalidSetting::new("alert", "names more than one rule alike"))?;
        Ok(objective)
    }

    #[must_use]
    pub fn range(&self, through: Timestamp) -> Range<Timestamp> {
        let end = self.interval.start(through);
        end.saturating_sub(self.window).unwrap_or(Timestamp::MIN)..end
    }

    pub fn evaluate<'stated>(&'stated self, probe: ProbeIdentity<'stated>, results: impl IntoIterator<Item = CheckResult>, through: Timestamp) -> ObjectiveReport<'stated> {
        let range = self.range(through);
        let mut checks = results.into_iter().map(|check| (self.interval.start(check.started), check)).filter(|(slot, _)| range.contains(slot)).collect::<Vec<_>>();
        checks.sort_by_key(|(slot, check)| (*slot, check.failure.is_none(), check.started));
        checks.dedup_by_key(|(slot, _)| *slot);
        let measure = |until: Timestamp, length: Duration| {
            let position = |time| checks.partition_point(|(slot, _)| *slot < time);
            let observed = checks.get(position(until.saturating_sub(length).unwrap_or(Timestamp::MIN))..position(until)).unwrap_or_default();
            let (available, failed) = observed.iter().fold((0, 0), |(available, failed), (_, check)| match check.failure {
                Some(_) => (available, failed + 1),
                None => (available + 1, failed),
            });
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
        let error_budget = Decimal::ONE - self.target;
        let burn_rate = |measured: Availability| Decimal::from(measured.failed) / (Decimal::from(measured.expected()) * error_budget);
        let alerts = self.alerts.iter().map(|rule| {
            let [long, short] = [rule.long, rule.short].map(|window| measure(range.end, window));
            let (allowed, expected) = (self.allowed_failures(rule.budget), Decimal::from(long.expected()));
            let firing = match (long.within(allowed), short.within(allowed * Decimal::from(short.expected()) / expected)) {
                (Some(false), Some(false)) => Some(true),
                (Some(true), _) | (_, Some(true)) => Some(false),
                _ => None,
            };
            BurnRateState { rule: rule.clone(), limit: allowed / (expected * error_budget), burn_rate: burn_rate(long).min(burn_rate(short)), long, short, firing }
        });
        let measured = measure(range.end, self.window);
        ObjectiveReport {
            probe,
            objective: self,
            through,
            measured,
            availability: Decimal::from(measured.available).checked_div(Decimal::from(measured.available + measured.failed)),
            met: measured.within(self.allowed_failures(Decimal::ONE)),
            budget_consumed: burn_rate(measured),
            outages,
            alerts: alerts.collect(),
        }
    }

    fn allowed_failures(&self, share: Decimal) -> Decimal { share * (Decimal::ONE - self.target) * Decimal::from(self.interval.count(self.window)) }
}

impl Availability {
    #[must_use]
    pub const fn expected(self) -> u32 { self.available + self.failed + self.unobserved }

    fn within(self, errors: Decimal) -> Option<bool> {
        let [proven, possible] = [self.failed + self.unobserved, self.failed].map(|failed| Decimal::from(failed) <= errors);
        (proven == possible).then_some(proven)
    }
}

// --- [REPORTS]

impl ObjectiveReport<'_> {
    #[must_use]
    pub fn definition(&self) -> String { format!("{} · {}", self.probe, self.objective.name) }

    pub fn rules(&self) -> impl Iterator<Item = &str> { self.alerts.iter().map(|state| state.rule.name.as_str()) }

    pub fn alerts(&self) -> impl Iterator<Item = Alert<&Self>> {
        self.alerts.iter().map(move |state| Alert { rule: state.rule.name.clone(), subject: self.probe.into(), firing: state.firing, evidence: self })
    }
}

impl fmt::Display for ObjectiveReport<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verdict = |state, met, missed| match state {
            Some(true) => met,
            Some(false) => missed,
            None => "undetermined",
        };
        let met = verdict(self.met, "met", "missed");
        let ServiceLevelObjective { name, target, window, .. } = self.objective;
        writeln!(out, "{} through {} · objective {name} of {}% {met} over {}", self.probe, self.through, (Decimal::ONE_HUNDRED * target).normalize(), format_duration(*window))?;
        writeln!(out, "{} available, {} failed, {} unobserved", self.measured.available, self.measured.failed, self.measured.unobserved)?;
        self.availability.iter().try_for_each(|availability| writeln!(out, "Availability {:.3}%", Decimal::ONE_HUNDRED * availability))?;
        self.outages.iter().try_for_each(|outage| {
            write!(out, "Outage from {}", outage.began)?;
            outage.recovered.iter().try_for_each(|recovered| write!(out, " through {recovered}"))?;
            outage.causes.iter().try_for_each(|cause| write!(out, " · {cause}"))?;
            writeln!(out)
        })?;
        self.alerts.iter().try_for_each(|BurnRateState { rule, burn_rate, firing, .. }| {
            writeln!(out, "Alert {} over {} and {} · {} · burn {burn_rate:.2}×", rule.name, format_duration(rule.short), format_duration(rule.long), verdict(*firing, "firing", "clear"))
        })
    }
}
