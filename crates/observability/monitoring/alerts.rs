use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{Span, SpanRelativeTo, Timestamp};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::errors::InvalidSetting;
use crate::objectives::{Availability, ObjectiveReport, ServiceLevelObjective, shown};
use crate::probes::ProbeIdentity;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AlertIdentity {
    pub definition: String,
    pub rule: String,
    pub subject: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alert<Evidence> {
    pub rule: String,
    pub subject: BTreeMap<String, String>,
    pub firing: Option<bool>,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BurnRateRule {
    pub name: String,
    #[serde(with = "rust_decimal::serde::float")]
    pub budget: Decimal,
    pub short: Duration,
    pub long: Duration,
}

impl FromStr for BurnRateRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidSetting::new("alert", format!("`{text}` is no name=budget:short-window:long-window, such as page=0.02:5m:1h"));
        let (name, windows) = text.split_once('=').filter(|(name, _)| !name.is_empty()).ok_or_else(refused)?;
        let [budget, short, long] = windows.split(':').collect::<Vec<_>>().try_into().map_err(|_| refused())?;
        Ok(Self { name: name.to_owned(), budget: budget.parse().map_err(|_| refused())?, short: window(short).ok_or_else(refused)?, long: window(long).ok_or_else(refused)? })
    }
}

impl fmt::Display for BurnRateRule {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}={}:{}:{}", self.name, self.budget, shown(self.short), shown(self.long)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BurnRateState {
    pub rule: BurnRateRule,
    #[serde(with = "rust_decimal::serde::float")]
    pub limit: Decimal,
    #[serde(with = "rust_decimal::serde::float")]
    pub burn_rate: Decimal,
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

#[derive(Debug, Clone, Copy, PartialEq, Serialize, strum::EnumDiscriminants)]
#[serde(rename_all = "snake_case")]
#[strum_discriminants(name(BoundKind), derive(strum::Display, strum::EnumString), strum(serialize_all = "snake_case"))]
pub enum Bound {
    Above { limit: f64, fresh_for: Duration },
    Below { limit: f64, fresh_for: Duration },
    Absent,
}

impl FromStr for ThresholdRule {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let rule = text.split_once('=').filter(|(name, _)| !name.is_empty()).and_then(|(name, stated)| {
            let (kind, settings) = stated.split_once(':')?;
            let limited = |bound: fn(f64, Duration) -> Bound| {
                let [limit, held, fresh_for] = settings.split(':').collect_array()?;
                let limit = limit.parse::<f64>().ok().filter(|limit| limit.is_finite())?;
                Some((bound(limit, window(fresh_for)?), window(held)?))
            };
            let (bound, held) = match kind.parse::<BoundKind>().ok()? {
                BoundKind::Above => limited(|limit, fresh_for| Bound::Above { limit, fresh_for }),
                BoundKind::Below => limited(|limit, fresh_for| Bound::Below { limit, fresh_for }),
                BoundKind::Absent => window(settings).map(|held| (Bound::Absent, held)),
            }?;
            Some(Self { name: name.to_owned(), bound, held })
        });
        rule.ok_or_else(|| {
            let reason = format!("`{text}` is no name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held, such as queue=above:1000:10m:3m");
            InvalidSetting::new("alert", reason)
        })
    }
}

impl fmt::Display for ThresholdRule {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, bound, held } = self;
        write!(out, "{name}={}", BoundKind::from(bound))?;
        match bound {
            Bound::Above { limit, fresh_for } | Bound::Below { limit, fresh_for } => write!(out, ":{limit}:{}:{}", shown(*held), shown(*fresh_for)),
            Bound::Absent => write!(out, ":{}", shown(*held)),
        }
    }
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

fn window(stated: &str) -> Option<Duration> { stated.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).ok() }

// --- [BURN_RATES]

impl BurnRateRule {
    pub(crate) fn evaluate(&self, objective: &ServiceLevelObjective, recent: impl Fn(Duration) -> Availability) -> BurnRateState {
        let (long, short) = (recent(self.long), recent(self.short));
        let errors = objective.errors(self.budget);
        let firing = match (long.within(errors), short.within(errors * Decimal::from(short.expected()) / Decimal::from(long.expected()))) {
            (Some(false), Some(false)) => Some(true),
            (Some(true), _) | (_, Some(true)) => Some(false),
            _ => None,
        };
        let limit = errors / (Decimal::from(long.expected()) * objective.error_budget());
        BurnRateState { rule: self.clone(), limit, burn_rate: objective.burn_rate(long).min(objective.burn_rate(short)), long, short, firing }
    }
}

impl ObjectiveReport<'_> {
    #[must_use]
    pub fn definition(&self) -> String { format!("{} · {}", self.probe, self.objective) }

    pub fn rules(&self) -> impl Iterator<Item = &str> { self.alerts.iter().map(|state| state.rule.name.as_str()) }

    pub fn alerts(&self) -> impl Iterator<Item = Alert<&Self>> {
        self.alerts.iter().map(move |state| Alert { rule: state.rule.name.clone(), subject: self.probe.into(), firing: state.firing, evidence: self })
    }
}

// --- [THRESHOLDS]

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
            let run = samples.rsplit(|(_, value)| value.partial_cmp(&limit) != Some(side)).next().unwrap_or_default();
            let firing = match run {
                [] => Some(false),
                [(began, _), ..] if latest.is_some_and(|(last, _)| last.duration_since(*began).unsigned_abs() >= self.held) => Some(true),
                _ => (run.len() < samples.len()).then_some(false),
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
