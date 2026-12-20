use core::fmt;
use core::str::FromStr;

use croner::CronError;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::fmt::temporal::{DateTimeParser, DateTimePrinter};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::Fault;

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "Expression<String>"))]
pub struct Cron {
    expression: Box<croner::Cron>,
    zone: TimeZone,
    dst: DstRule,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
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

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(untagged, deny_unknown_fields)]
enum Expression<Text> {
    Utc(Text),
    Zoned {
        expression: Text,
        #[serde(with = "jiff::fmt::serde::tz::required")]
        #[cfg_attr(feature = "schemars", schemars(with = "String"))]
        zone: TimeZone,
        #[serde(default, skip_serializing_if = "is_default")]
        dst: DstRule,
    },
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

impl Serialize for Cron {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let expression = self.expression();
        match (self.zone == TimeZone::UTC, self.dst) {
            (true, DstRule::SingleValue) => Expression::Utc(expression),
            _ => Expression::Zoned { expression, zone: self.zone.clone(), dst: self.dst },
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Cron {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Expression::<String>::deserialize(deserializer)? {
            Expression::Utc(expression) => expression.parse(),
            Expression::Zoned { expression, zone, dst } => Self::with_dst(&expression, zone, dst),
        }
        .map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for Cron {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.expression())?;
        if self.zone == TimeZone::UTC {
            return Ok(());
        }
        match DateTimePrinter::new().time_zone_to_string(&self.zone) {
            Ok(zone) => write!(formatter, " [{zone}]"),
            Err(_) => formatter.write_str(" [unnamed time zone]"),
        }
    }
}

impl FromStr for Cron {
    type Err = Fault;

    fn from_str(expression: &str) -> Result<Self, Self::Err> {
        match expression.strip_suffix(']').and_then(|base| base.rsplit_once(" [")) {
            Some((expression, name)) => {
                let zone = DateTimeParser::new().parse_time_zone(name).map_err(|source| Fault::TimeZone { name: name.to_owned(), source })?;
                Self::in_zone(expression, zone)
            }
            None => Self::in_zone(expression, TimeZone::UTC),
        }
    }
}

impl Cron {
    pub fn in_zone(expression: &str, zone: TimeZone) -> Result<Self, Fault> { Self::with_dst(expression, zone, DstRule::default()) }

    pub fn with_dst(expression: &str, zone: TimeZone, dst: DstRule) -> Result<Self, Fault> {
        let refused = |source| Fault::Cron { expression: expression.to_owned(), source };
        let parsed = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).fixed_time_rule(dst.native()).build().parse(expression).map_err(refused)?;
        parsed.find_next_occurrence(&Timestamp::UNIX_EPOCH.to_zoned_datetime(zone.clone()), true).map_err(refused)?;
        Ok(Self { expression: Box::new(parsed), zone, dst })
    }

    #[must_use]
    pub fn expression(&self) -> &str { self.expression.as_str() }

    #[must_use]
    pub const fn zone(&self) -> &TimeZone { &self.zone }

    #[must_use]
    pub const fn dst_rule(&self) -> DstRule { self.dst }

    #[must_use]
    pub fn describe(&self) -> String { self.expression.describe() }

    pub fn matches(&self, at: Timestamp) -> Result<bool, CronError> { self.expression.is_time_matching(&at.to_zoned_datetime(self.zone.clone())) }

    pub fn upcoming(&self, after: Timestamp) -> impl Iterator<Item = Timestamp> + '_ { self.expression.iter_after(after.to_zoned_datetime(self.zone.clone())).map(|slot| slot.timestamp()) }

    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> { self.slot(at, |schedule, time| schedule.find_previous_occurrence(time, true)) }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.slot(at, |schedule, time| schedule.find_next_occurrence(time, false)) }

    fn slot(&self, at: Timestamp, search: impl FnOnce(&croner::Cron, &ZonedDateTime) -> Result<ZonedDateTime, CronError>) -> Option<Timestamp> {
        search(&self.expression, &at.to_zoned_datetime(self.zone.clone())).ok().map(|slot| slot.timestamp())
    }
}
