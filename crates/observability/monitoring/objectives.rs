use core::{fmt, ops::Range, str::FromStr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::InvalidSetting;
use crate::alerts::{Alert, AlertState, Coverage, Evaluation, Rule, format_duration, parse_duration};
use crate::probes::{CheckResult, FailureKind, ProbeIdentity};
use crate::schedules::Interval;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "storage")]
pub(crate) mod checks;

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
    rules: Vec<Rule<BurnRate>>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[display("{budget}:{}:{}", format_duration(*short), format_duration(*long))]
pub struct BurnRate {
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub budget: Decimal,
    pub short: Duration,
    pub long: Duration,
}

impl FromStr for BurnRate {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let read = |[budget, short, long]: [&str; 3]| Some(Self { budget: budget.parse().ok()?, short: parse_duration(short)?, long: parse_duration(long)? });
        let fields = text.split(':').collect_array().and_then(read);
        fields.ok_or_else(|| InvalidSetting::new("alert", format!("`{text}` is no condition such as `0.02:5m:1h`: a share of the error budget, then a short and a long window")))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectiveReport<'objective> {
    pub probe: ProbeIdentity<'objective>,
    pub objective: &'objective ServiceLevelObjective,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    pub measured: Availability,
    #[serde(serialize_with = "rust_decimal::serde::float_option::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<f64>"))]
    pub availability: Option<Decimal>,
    pub state: AlertState,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub budget_consumed: Decimal,
    pub outages: Vec<Outage>,
    pub alerts: Vec<BurnRateState>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BurnRateState {
    pub rule: Rule<BurnRate>,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub limit: Decimal,
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[cfg_attr(feature = "schema", schemars(with = "f64"))]
    pub burn_rate: Decimal,
    pub long: Availability,
    pub short: Availability,
    pub state: AlertState,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Availability {
    pub available: u64,
    pub failed: u64,
    pub unobserved: u64,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outage {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub began: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub recovered: Option<Timestamp>,
    pub measured: Availability,
    #[cfg_attr(feature = "schema", schemars(with = "BTreeSet<String>"))]
    pub causes: BTreeSet<FailureKind>,
}

// --- [EVALUATION]

impl ServiceLevelObjective {
    pub fn new(name: String, target: Decimal, window: Duration, interval: Duration, rules: impl IntoIterator<Item = Rule<BurnRate>>) -> Result<Self, InvalidSetting> {
        let objective = Self { name, target, window, interval: interval.try_into()?, rules: rules.into_iter().collect() };
        (Decimal::ZERO < target && target < Decimal::ONE).ok_or_else(|| InvalidSetting::new("target", format!("is {target}, outside zero to one")))?;
        (1..u32::MAX).contains(&objective.interval.count(window)).ok_or_else(|| InvalidSetting::new("window", format!("holds no check or more than {}", u32::MAX - 1)))?;
        objective.rules.iter().try_for_each(|Rule { name: rule, condition: BurnRate { budget, short, long }, .. }| {
            [interval, *short, *long, window].is_sorted().ok_or_else(|| {
                let [short, long, interval, window] = [*short, *long, interval, window].map(format_duration);
                InvalidSetting::new("alert", format!("{rule} has windows {short} and {long} out of order between {interval} and {window}"))
            })?;
            let allowed = *budget * (Decimal::ONE - target) * Decimal::from(objective.interval.count(window));
            (Decimal::ZERO < *budget && *budget <= Decimal::ONE && allowed < objective.interval.count(*long).into())
                .ok_or_else(|| InvalidSetting::new("alert", format!("{rule} spends {budget} of the budget, more than {} can spend", format_duration(*long))))
        })?;
        objective.rules.iter().map(|rule| &rule.name).all_unique().ok_or_else(|| InvalidSetting::new("alert", "names more than one rule alike"))?;
        Ok(objective)
    }

    #[must_use]
    pub fn range(&self, through: Timestamp) -> Range<Timestamp> {
        let end = self.interval.start(through);
        end.saturating_sub(self.window).unwrap_or(Timestamp::MIN)..end
    }

    pub fn evaluate<'objective>(&'objective self, probe: ProbeIdentity<'objective>, results: impl IntoIterator<Item = CheckResult>, through: Timestamp) -> ObjectiveReport<'objective> {
        let range = self.range(through);
        let mut checks = results.into_iter().map(|check| (self.interval.start(check.started), check)).filter(|(slot, _)| range.contains(slot)).collect::<Vec<_>>();
        checks.sort_by_key(|(slot, check)| (*slot, check.failure.is_none(), check.started));
        checks.dedup_by_key(|(slot, _)| *slot);
        let requests = checks.iter().map(|(_, check)| u128::from(check.requests)).sum::<u128>();
        let average = |missing: u32| match requests {
            0 => missing.into(),
            requests => u64::try_from((u128::from(missing) * requests).div_ceil(checks.len() as u128)).unwrap_or(u64::MAX),
        };
        let measure = |until: Timestamp, length: Duration| {
            let position = |time| checks.partition_point(|(slot, _)| *slot < time);
            let read = checks.get(position(until.saturating_sub(length).unwrap_or(Timestamp::MIN))..position(until)).unwrap_or_default();
            let (requests, failed) = read.iter().fold((0, 0), |(requests, failed), (_, check)| (requests + check.requests, failed + check.failed));
            let missing = self.interval.count(length).saturating_sub(u32::try_from(read.len()).unwrap_or(u32::MAX));
            Availability { available: requests.saturating_sub(failed), failed, unobserved: average(missing) }
        };
        let error_budget = Decimal::ONE - self.target;
        let is_down = |check: &CheckResult| Decimal::from(check.failed) > error_budget * Decimal::from(check.requests);
        let served = checks.iter().filter(|(_, check)| check.requests > 0).collect::<Vec<_>>();
        let outages = served.split_inclusive(|(_, check)| !is_down(check)).filter_map(|run| {
            let (slot, first) = run.first().filter(|(_, check)| is_down(check))?;
            let recovery = run.last().filter(|(_, check)| !is_down(check));
            let until = recovery.map_or(range.end, |(at, _)| *at);
            Some(Outage {
                began: first.started,
                recovered: recovery.map(|(_, check)| check.started),
                measured: measure(until, until.duration_since(*slot).unsigned_abs()),
                causes: run.iter().filter(|(_, check)| is_down(check)).filter_map(|(_, check)| check.failure).collect(),
            })
        });
        let measured = measure(range.end, self.window);
        let allowed = |budget: Decimal| budget * error_budget * Decimal::from(measured.expected());
        let rate = |failed: Decimal, expected: u64| failed.checked_div(Decimal::from(expected) * error_budget).unwrap_or_default();
        let burn_rate = |measured: Availability| rate(measured.failed.into(), measured.expected());
        let alerts = self.rules.iter().map(|rule| {
            let [long, short] = [rule.condition.long, rule.condition.short].map(|window| measure(range.end, window));
            let allowed = allowed(rule.condition.budget);
            let allowed_shortly = (allowed * Decimal::from(short.expected())).checked_div(long.expected().into()).unwrap_or_default();
            BurnRateState {
                rule: rule.clone(),
                limit: rate(allowed, long.expected()),
                burn_rate: burn_rate(long).min(burn_rate(short)),
                long,
                short,
                state: long.exceeds(allowed).min(short.exceeds(allowed_shortly)),
            }
        });
        ObjectiveReport {
            probe,
            objective: self,
            through,
            measured,
            availability: Decimal::from(measured.available).checked_div(Decimal::from(measured.available + measured.failed)),
            state: measured.exceeds(allowed(Decimal::ONE)),
            budget_consumed: burn_rate(measured),
            outages: outages.collect(),
            alerts: alerts.collect(),
        }
    }
}

impl Availability {
    #[must_use]
    pub const fn expected(self) -> u64 { self.available + self.failed + self.unobserved }

    fn exceeds(self, allowed: Decimal) -> AlertState { AlertState::decided(Decimal::from(self.failed) > allowed, Decimal::from(self.failed + self.unobserved) > allowed) }
}

// --- [REPORTS]

impl ObjectiveReport<'_> {
    #[must_use]
    pub fn definition(&self) -> String { format!("{} · {}", self.probe, self.objective.name) }

    #[must_use]
    pub fn evaluation(&self) -> Evaluation<&Self> {
        let ProbeIdentity { namespace, environment, name, .. } = self.probe;
        let subject = BTreeMap::from([("namespace", namespace), ("environment", environment), ("name", name)].map(|(label, value)| (label.to_owned(), value.to_owned())));
        let alert =
            |BurnRateState { rule, state, .. }: &BurnRateState| Alert { rule: rule.name.clone(), subject: subject.clone(), state: *state, severity: rule.severity, since: None, evidence: self };
        Evaluation { rules: self.alerts.iter().map(|state| state.rule.name.clone()).collect(), alerts: self.alerts.iter().map(alert).collect(), coverage: Coverage::default() }
    }
}

impl fmt::Display for ObjectiveReport<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let result = match self.state {
            AlertState::Clear => "met",
            AlertState::Undetermined => "undetermined",
            AlertState::Firing => "missed",
        };
        let ServiceLevelObjective { name, target, window, .. } = self.objective;
        writeln!(out, "{} through {} · objective {name} of {}% {result} over {}", self.probe, self.through, (Decimal::ONE_HUNDRED * target).normalize(), format_duration(*window))?;
        writeln!(out, "{} available, {} failed, {} unobserved", self.measured.available, self.measured.failed, self.measured.unobserved)?;
        self.availability.iter().try_for_each(|availability| writeln!(out, "Availability {:.3}%", Decimal::ONE_HUNDRED * availability))?;
        self.outages.iter().try_for_each(|outage| {
            write!(out, "Outage from {}", outage.began)?;
            outage.recovered.iter().try_for_each(|recovered| write!(out, " through {recovered}"))?;
            outage.causes.iter().try_for_each(|cause| write!(out, " · {cause}"))?;
            writeln!(out)
        })?;
        self.alerts.iter().try_for_each(|BurnRateState { rule, burn_rate, state, .. }| {
            writeln!(out, "Alert {} over {} and {} · {state} · burn {burn_rate:.2}×", rule.name, format_duration(rule.condition.short), format_duration(rule.condition.long))
        })
    }
}
