use core::fmt;
use core::str::FromStr;

use croner::CronError;
use croner::parser::{CronParser, Seconds, Year};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

use crate::error::WorkerError;

#[derive(Debug, Clone, serde_with::DeserializeFromStr, serde_with::SerializeDisplay)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct Cron(Box<croner::Cron>);

impl fmt::Display for Cron {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(self.0.as_str()) }
}

impl FromStr for Cron {
    type Err = WorkerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let holed = s.split_whitespace().any(|field| field.split(',').any(str::is_empty));
        (!holed).ok_or_else(|| WorkerError::EmptyElement { expression: s.to_owned() })?;
        let refused = |source| WorkerError::Cron { expression: s.to_owned(), source };
        let schedule = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build().parse(s).map_err(refused)?;
        schedule.find_next_occurrence(&Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC), true).map_err(refused)?;
        Ok(Self(Box::new(schedule)))
    }
}

impl Cron {
    #[must_use]
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> {
        self.slot(at, |schedule, time| schedule.find_previous_occurrence(time, true))
    }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> {
        self.slot(at, |schedule, time| schedule.find_next_occurrence(time, false))
    }

    fn slot(&self, at: Timestamp, search: impl FnOnce(&croner::Cron, &ZonedDateTime) -> Result<ZonedDateTime, CronError>) -> Option<Timestamp> {
        search(&self.0, &at.to_zoned_datetime(TimeZone::UTC)).ok().map(|slot| slot.timestamp())
    }
}
