use core::{iter, str::FromStr, time::Duration};

use croner::CronError;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::fmt::temporal::{DateTimeParser, DateTimePrinter};
use jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DURATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(with = "String", inline, extend("format" = "microseconds"))]
#[serde(try_from = "Span")]
pub struct PositiveDuration(#[serde(serialize_with = "jiff::fmt::serde::unsigned_duration::required::serialize")] Duration);

impl PositiveDuration {
    pub const MAX: Self = Self(Duration::from_hours(24 * 365 * 1_000));

    pub const fn new(length: Duration) -> Option<Self> {
        match length.as_micros() {
            micros @ 1.. if micros <= Self::MAX.0.as_micros() && length.subsec_nanos().is_multiple_of(1_000) => Some(Self(length)),
            _ => None,
        }
    }

    pub const fn get(self) -> Duration { self.0 }

    pub const fn week() -> Self { Self(Duration::from_hours(7 * 24)) }
}

impl TryFrom<Span> for PositiveDuration {
    type Error = DurationError;

    fn try_from(span: Span) -> Result<Self, Self::Error> { duration_with_fixed_days(span).and_then(Duration::try_from).ok().and_then(Self::new).ok_or(DurationError(span)) }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("`{0:#}` is not a span of time above zero in whole microseconds, up to a thousand years and with no month or year")]
pub struct DurationError(pub Span);

// --- [CRON]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub cron: Cron,
    #[serde(default)]
    pub name: String = String::new(),
    #[serde(default)]
    pub missed: MissedTimes = MissedTimes::Newest,
}

impl From<Cron> for Schedule {
    fn from(cron: Cron) -> Self { Self { cron, .. } }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MissedTimes {
    #[default]
    Newest,
    All,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, SerializeDisplay, DeserializeFromStr, schemars::JsonSchema)]
#[schemars(with = "String")]
#[display("{text}")]
pub struct Cron {
    expression: Box<croner::Cron>,
    zone: TimeZone,
    text: String,
}

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum ScheduleError {
    #[error("cron expression `{expression}` is refused")]
    Expression { expression: String, source: CronError },
    #[error("time zone `{name}` is refused")]
    TimeZone { name: String, source: jiff::Error },
    #[error("daylight saving rule `{0}` is not one of single-value, no-wildcard and all")]
    DaylightSaving(String),
}

impl Cron {
    pub fn new(expression: &str, zone: TimeZone, rule: FixedTimeRule) -> Result<Self, ScheduleError> {
        let refused = |source| ScheduleError::Expression { expression: expression.to_owned(), source };
        let parsed = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).fixed_time_rule(rule).build().parse(expression).map_err(refused)?;
        parsed.find_next_occurrence(&Timestamp::now().to_zoned_datetime(zone.clone()), false).map_err(refused)?;
        let name = DateTimePrinter::new().time_zone_to_string(&zone).map_err(|source| ScheduleError::TimeZone { name: format!("{zone:?}"), source })?;
        let text = match (name.as_str(), rule) {
            ("UTC", FixedTimeRule::SingleValue) => parsed.to_string(),
            (name, FixedTimeRule::SingleValue) => format!("{parsed} [{name}]"),
            (name, FixedTimeRule::NoWildcard) => format!("{parsed} [{name}] no-wildcard"),
            (name, FixedTimeRule::All) => format!("{parsed} [{name}] all"),
        };
        Ok(Self { expression: Box::new(parsed), zone, text })
    }

    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> {
        let second = Timestamp::from_second(at.as_second()).ok()?;
        self.expression.find_previous_occurrence(&second.to_zoned_datetime(self.zone.clone()), true).ok().map(|slot| slot.timestamp())
    }

    pub fn preceding(&self, at: Timestamp) -> Option<Timestamp> { self.newest(at.checked_sub(SignedDuration::from_nanos(1)).ok()?) }

    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.expression.find_next_occurrence(&at.to_zoned_datetime(self.zone.clone()), false).ok().map(|slot| slot.timestamp()) }

    pub fn due(&self, missed: MissedTimes, last: Option<Timestamp>, since: Timestamp, now: Timestamp) -> impl Iterator<Item = Timestamp> {
        let first = match missed {
            MissedTimes::All => last.map_or_else(|| self.newest(since), |last| self.following(last)),
            MissedTimes::Newest => self.newest(now).filter(|slot| Some(*slot) > last),
            MissedTimes::Skip => self.newest(now).filter(|slot| Some(*slot) > last.max(Some(since))),
        };
        iter::successors(first, |slot| self.following(*slot)).take_while(move |slot| *slot <= now)
    }
}

impl FromStr for Cron {
    type Err = ScheduleError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let zoned = text.rsplit_once(" [").and_then(|(expression, zoned)| Some((expression, zoned.split_once(']')?)));
        let (expression, (name, rule)) = zoned.unwrap_or((text, ("UTC", "")));
        let zone = match name {
            "UTC" => TimeZone::UTC,
            name => DateTimeParser::new().parse_time_zone(name).map_err(|source| ScheduleError::TimeZone { name: name.to_owned(), source })?,
        };
        let rule = match rule.trim() {
            "" | "single-value" => FixedTimeRule::SingleValue,
            "no-wildcard" => FixedTimeRule::NoWildcard,
            "all" => FixedTimeRule::All,
            unknown => return Err(ScheduleError::DaylightSaving(unknown.to_owned())),
        };
        Self::new(expression, zone, rule)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn duration_with_fixed_days(span: Span) -> Result<SignedDuration, jiff::Error> { span.to_duration(SpanRelativeTo::days_are_24_hours()) }
