use core::fmt;
use core::str::FromStr;

use croner::CronError;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::Timestamp;
use jiff::fmt::temporal::{DateTimeParser, DateTimePrinter};
use jiff::tz::TimeZone;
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
        parsed.find_next_occurrence(&Timestamp::now().to_zoned_datetime(zone.clone()), false).map_err(refused)?;
        DateTimePrinter::new().time_zone_to_string(&zone).map_err(|source| ScheduleError::TimeZone { name: format!("{zone:?}"), source })?;
        Ok(Self { expression: Box::new(parsed), zone, dst })
    }

    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> { self.expression.find_previous_occurrence(&at.to_zoned_datetime(self.zone.clone()), true).ok().map(|slot| slot.timestamp()) }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.expression.find_next_occurrence(&at.to_zoned_datetime(self.zone.clone()), false).ok().map(|slot| slot.timestamp()) }
}

impl fmt::Display for Cron {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { expression, zone, dst } = self;
        let name = DateTimePrinter::new().time_zone_to_string(zone).map_err(|_unnamed| fmt::Error)?;
        match (name.as_str(), dst) {
            ("UTC", DstRule::SingleValue) => write!(formatter, "{expression}"),
            (name, DstRule::SingleValue) => write!(formatter, "{expression} [{name}]"),
            (name, dst) => write!(formatter, "{expression} [{name}] {dst}"),
        }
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
