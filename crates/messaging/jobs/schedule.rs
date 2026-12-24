use core::fmt;
use core::str::FromStr;

use croner::CronError;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::fmt::temporal::{DateTimeParser, DateTimePrinter};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum MissedTimes {
    #[default]
    Newest,
    All,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, SerializeDisplay, DeserializeFromStr)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct Cron {
    expression: Box<croner::Cron>,
    zone: TimeZone,
    dst: DstRule,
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

impl DstRule {
    const fn native(self) -> FixedTimeRule {
        match self {
            Self::SingleValue => FixedTimeRule::SingleValue,
            Self::NoWildcard => FixedTimeRule::NoWildcard,
            Self::All => FixedTimeRule::All,
        }
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ScheduleError {
    #[error("cron expression `{expression}` is refused")]
    Expression { expression: String, source: CronError },
    #[error("time zone `{name}` is refused")]
    TimeZone { name: String, source: jiff::Error },
    #[error("daylight saving rule `{0}` is not one of single-value, no-wildcard and all")]
    DaylightSaving(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Cron {
    pub fn new(expression: &str, zone: TimeZone, dst: DstRule) -> Result<Self, ScheduleError> {
        let refused = |source| ScheduleError::Expression { expression: expression.to_owned(), source };
        let parsed = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).fixed_time_rule(dst.native()).build().parse(expression).map_err(refused)?;
        parsed.find_next_occurrence(&Timestamp::UNIX_EPOCH.to_zoned_datetime(zone.clone()), true).map_err(refused)?;
        DateTimePrinter::new().time_zone_to_string(&zone).map_err(|source| ScheduleError::TimeZone { name: format!("{zone:?}"), source })?;
        Ok(Self { expression: Box::new(parsed), zone, dst })
    }

    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> { self.slot(at, |schedule, time| schedule.find_previous_occurrence(time, true)) }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.slot(at, |schedule, time| schedule.find_next_occurrence(time, false)) }

    fn slot(&self, at: Timestamp, search: impl FnOnce(&croner::Cron, &ZonedDateTime) -> Result<ZonedDateTime, CronError>) -> Option<Timestamp> {
        search(&self.expression, &at.to_zoned_datetime(self.zone.clone())).ok().map(|slot| slot.timestamp())
    }
}

impl fmt::Display for Cron {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { expression, zone, dst } = self;
        formatter.write_str(expression.as_str())?;
        match (*zone == TimeZone::UTC, dst) {
            (true, DstRule::SingleValue) => Ok(()),
            (_, dst) => {
                write!(formatter, " [{}]", DateTimePrinter::new().time_zone_to_string(zone).map_err(|_unnamed| fmt::Error)?)?;
                (*dst != DstRule::default()).then(|| write!(formatter, " {dst}")).transpose().map(drop)
            }
        }
    }
}

impl FromStr for Cron {
    type Err = ScheduleError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.rsplit_once(" [").and_then(|(expression, zoned)| Some((expression, zoned.split_once(']')?))) {
            Some((expression, (name, rule))) => {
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
            None => Self::new(text, TimeZone::UTC, DstRule::default()),
        }
    }
}
