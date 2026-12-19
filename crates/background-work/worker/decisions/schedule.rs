use core::str::FromStr;

use croner::CronError;
use croner::parser::{CronParser, Seconds, Year};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

use crate::WorkerError;

#[derive(Debug, Clone, serde_with::DeserializeFromStr)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct Cron(Box<croner::Cron>);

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
    pub fn newest(&self, at: Timestamp) -> Option<Timestamp> { self.slot(croner::Cron::find_previous_occurrence, at, true) }

    #[must_use]
    pub fn following(&self, at: Timestamp) -> Option<Timestamp> { self.slot(croner::Cron::find_next_occurrence, at, false) }

    fn slot(&self, search: fn(&croner::Cron, &ZonedDateTime, bool) -> Result<ZonedDateTime, CronError>, at: Timestamp, inclusive: bool) -> Option<Timestamp> {
        match search(&self.0, &at.to_zoned_datetime(TimeZone::UTC), inclusive) {
            Ok(slot) => Some(slot.timestamp()),
            Err(
                CronError::TimeSearchLimitExceeded
                | CronError::InvalidDate
                | CronError::InvalidTime
                | CronError::EmptyPattern
                | CronError::InvalidPattern(_)
                | CronError::IllegalCharacters(_)
                | CronError::ComponentError(_),
            ) => None,
        }
    }
}
