use core::{iter, str::FromStr, time::Duration};

use croner::CronError;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::fmt::temporal::{DateTimeParser, DateTimePrinter};
use jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
#[cfg(feature = "runtime")]
use serde::{Deserializer, de::Error};
#[cfg(feature = "runtime")]
use serde_with::DeserializeAs;
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DURATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(with = "String"))]
#[serde(try_from = "Span")]
pub struct PositiveDuration(#[serde(serialize_with = "jiff::fmt::serde::unsigned_duration::required::serialize")] Duration);

impl PositiveDuration {
    pub const MAX: Self = Self(Duration::from_hours(24 * 365 * 1_000));

    #[must_use]
    pub const fn new(length: Duration) -> Option<Self> {
        match length.as_micros() {
            micros @ 1.. if micros <= Self::MAX.0.as_micros() && length.subsec_nanos().is_multiple_of(1_000) => Some(Self(length)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> Duration { self.0 }

    #[must_use]
    pub const fn week() -> Self { Self(Duration::from_hours(7 * 24)) }
}

impl TryFrom<Span> for PositiveDuration {
    type Error = DurationError;

    fn try_from(span: Span) -> Result<Self, Self::Error> { duration_with_fixed_days(span).and_then(Duration::try_from).ok().and_then(Self::new).ok_or(DurationError(span)) }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("`{0:#}` is not a span of time above zero in whole microseconds, up to a thousand years and with no month or year")]
pub struct DurationError(pub Span);

#[cfg(feature = "bindings")]
#[derive(schemars::JsonSchema)]
#[schemars(inline, extend("format" = "microseconds", "pattern" = "^[0-9]+us$"))]
#[expect(dead_code, reason = "Stands for a duration in the schema of the worker protocol")]
pub(crate) struct Microseconds(String);

#[cfg(feature = "runtime")]
pub(crate) struct NonnegativeDuration;

#[cfg(feature = "runtime")]
impl<'de> DeserializeAs<'de, Duration> for NonnegativeDuration {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        duration_with_fixed_days(Span::deserialize(deserializer)?).map(|length| length.max(SignedDuration::ZERO).unsigned_abs()).map_err(D::Error::custom)
    }
}

// --- [CRON]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum MissedTimes {
    #[default]
    Newest,
    All,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, SerializeDisplay, DeserializeFromStr)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(with = "String"))]
#[display("{text}")]
pub struct Cron {
    expression: Box<croner::Cron>,
    zone: TimeZone,
    text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "kebab-case")]
#[from_str(rename_all = "kebab-case")]
pub enum DstRule {
    #[default]
    SingleValue,
    NoWildcard,
    All,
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
    pub fn new(expression: &str, zone: TimeZone, dst: DstRule) -> Result<Self, ScheduleError> {
        let refused = |source| ScheduleError::Expression { expression: expression.to_owned(), source };
        let dst_rule = match dst {
            DstRule::SingleValue => FixedTimeRule::SingleValue,
            DstRule::NoWildcard => FixedTimeRule::NoWildcard,
            DstRule::All => FixedTimeRule::All,
        };
        let parsed = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).fixed_time_rule(dst_rule).build().parse(expression).map_err(refused)?;
        parsed.find_next_occurrence(&Timestamp::now().to_zoned_datetime(zone.clone()), false).map_err(refused)?;
        let name = DateTimePrinter::new().time_zone_to_string(&zone).map_err(|source| ScheduleError::TimeZone { name: format!("{zone:?}"), source })?;
        let text = match (name.as_str(), dst) {
            ("UTC", DstRule::SingleValue) => parsed.to_string(),
            (name, DstRule::SingleValue) => format!("{parsed} [{name}]"),
            (name, dst) => format!("{parsed} [{name}] {dst}"),
        };
        Ok(Self { expression: Box::new(parsed), zone, text })
    }

    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> {
        let second = Timestamp::from_second(at.as_second()).ok()?;
        self.expression.find_previous_occurrence(&second.to_zoned_datetime(self.zone.clone()), true).ok().map(|slot| slot.timestamp())
    }

    #[must_use]
    pub fn preceding(&self, at: Timestamp) -> Option<Timestamp> { self.newest(at.checked_sub(SignedDuration::from_nanos(1)).ok()?) }

    #[must_use]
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
        let dst = match rule.trim() {
            "" => DstRule::default(),
            rule => rule.parse().map_err(|_unknown| ScheduleError::DaylightSaving(rule.to_owned()))?,
        };
        Self::new(expression, zone, dst)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "runtime")]
pub(crate) fn truncate_interval(length: Duration) -> Duration {
    let length = length.min(PositiveDuration::MAX.get());
    Duration::new(length.as_secs(), length.subsec_micros() * 1_000)
}

fn duration_with_fixed_days(span: Span) -> Result<SignedDuration, jiff::Error> { span.to_duration(SpanRelativeTo::days_are_24_hours()) }
