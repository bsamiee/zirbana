use core::iter;
use core::ops::Range;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use croner::time::{days_in_month, is_leap_year};
use croner::{Cron, CronPattern, Weekday};
use futures::future;
use hmac_sha256::Hash;
use itertools::{Either, Itertools, iproduct};
use jiff::tz::TimeZone;
use nonempty_collections::NEVec;
use zirbana_machine::files::Entry;

use crate::errors::{Field, ServiceError};
use crate::manager::{Manager, ServiceManager};
use crate::plan::{Action, Change};
use crate::service::{ServiceId, grouped};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::Start;
use crate::{launchd, systemd};

// --- [VALUES] --------------------------------------------------------------------------

const WEEKDAYS: Range<u16> = 0..7;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Schedule {
    Calendar { patterns: NEVec<Cron>, zone: Option<TimeZone> },
    Interval(Duration),
}

#[derive(Debug, Clone)]
pub struct ScheduledService {
    pub id: ServiceId,
    pub schedule: Schedule,
    pub program: String,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub working_directory: Option<PathBuf>,
    pub background: bool,
}

impl ScheduledService {
    pub(crate) fn timing<Rows>(&self, manager: &ServiceManager, stated: impl Fn(Recurrence) -> Option<Rows>) -> Result<Either<BTreeSet<Rows::Item>, Duration>, ServiceError>
    where Rows: IntoIterator<Item: Ord> {
        let lowered = |recurrences: Vec<Recurrence>| recurrences.into_iter().map(&stated).collect::<Option<Vec<_>>>();
        match &self.schedule {
            Schedule::Calendar { patterns, .. } => {
                let (rows, refused): (Vec<_>, Vec<_>) = patterns.iter().map(|cron| Recurrence::of(cron).and_then(lowered).ok_or_else(|| cron.to_string())).partition_result();
                match refused.as_slice() {
                    [] => Ok(Either::Left(rows.into_iter().flatten().flatten().collect())),
                    refused => Err(manager.unsupported(&self.id.name, Field::Schedule, refused.join(", "))),
                }
            }
            Schedule::Interval(every) if every.is_zero() => Err(manager.unsupported(&self.id.name, Field::Schedule, crate::errors::duration(*every).to_string())),
            Schedule::Interval(every) => {
                let calendar = Recurrence::every(&self.id.name, *every).and_then(lowered);
                Ok(calendar.map_or(Either::Right(*every), |rows| Either::Left(rows.into_iter().flatten().collect())))
            }
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Recurrence {
    pub(crate) years: Vec<u16>,
    pub(crate) months: Vec<u16>,
    pub(crate) days: Vec<u16>,
    pub(crate) from_end: bool,
    pub(crate) weekdays: Vec<u16>,
    pub(crate) hours: Vec<u16>,
    pub(crate) minutes: Vec<u16>,
    pub(crate) seconds: Vec<u16>,
}

impl Recurrence {
    fn of(Cron { pattern }: &Cron) -> Option<Vec<Self>> {
        const COMMON_AND_LEAP: [i32; 2] = [2_023, 2_024];
        let CronPattern { seconds, minutes, hours, months, years, .. } = pattern;
        let years_values = years.values();
        let sampled = COMMON_AND_LEAP.into_iter().filter(|&sample| years_values.iter().any(|&year| is_leap_year(year.into()) == is_leap_year(sample))).collect::<Vec<_>>();
        let dates = iproduct!(sampled, months.values(), 1..=31, WEEKDAYS).filter_map(|(year, month, day, weekday)| {
            let matched = pattern.day_match(year, month.into(), day.into(), Weekday::from_days_from_sunday(weekday.into())).ok()?;
            let length = u16::try_from(days_in_month(year, month.into())).ok()?;
            Some((matched, [(false, day, weekday), (true, length + 1 - day, weekday)]))
        });
        let (held, missed): (Vec<_>, Vec<_>) = dates.partition_map(|(matched, places)| if matched { Either::Left(places) } else { Either::Right(places) });
        let steady = &held.iter().flatten().copied().collect::<BTreeSet<_>>() - &missed.iter().flatten().copied().collect();
        let (ends, starts): (BTreeSet<_>, BTreeSet<_>) = steady.into_iter().partition(|&(from_end, ..)| from_end);
        let loose = held.iter().filter(|[start, _]| !starts.contains(start)).map(|&[_, end]| end).filter(|end| ends.contains(end));
        let both = iter::chain(starts.clone(), loose).collect();
        let places = [starts, ends, both].into_iter().find(|places| held.iter().all(|date| date.iter().any(|place| places.contains(place))))?;
        let days = grouped::<_, _, BTreeSet<_>>(places.into_iter().map(|(from_end, day, weekday)| ((from_end, day), [weekday])));
        let longest = iter::chain(&held, &missed).flatten().map(|&(_, day, _)| day).max()?;
        let [months, hours, minutes, seconds] = [months, hours, minutes, seconds].map(|unit| restricted(unit.values(), unit.min..=unit.max));
        let clock = Self { years: restricted(years_values, years.min..=years.max), months, hours, minutes, seconds, ..Self::default() };
        let shared = days.iter().map(|(&(from_end, _), weekdays)| (from_end, weekdays)).collect::<BTreeSet<_>>();
        let recurrences = shared.into_iter().map(|(from_end, weekdays)| {
            let common = days.iter().filter(|((end, _), on)| *end == from_end && on.is_superset(weekdays)).map(|(&(_, day), _)| day);
            let span = restricted(common.collect(), 1..=longest);
            let from_end = from_end && !span.is_empty();
            Self { days: span, from_end, weekdays: restricted(weekdays.iter().copied().collect(), WEEKDAYS), ..clock.clone() }
        });
        Some(recurrences.collect::<Vec<_>>()).filter(|recurrences| !recurrences.is_empty())
    }

    fn every(name: &str, period: Duration) -> Option<Vec<Self>> {
        const HOUR: u16 = 60;
        const DAY: u16 = 24 * HOUR;
        const WEEK: u16 = 7 * DAY;
        let step = u16::try_from(period.as_secs() / 60).ok().filter(|&step| Duration::from_mins(step.into()) == period)?;
        let calendar = DAY.is_multiple_of(step) || (step.is_multiple_of(HOUR) && WEEK.is_multiple_of(step));
        let [first, second, ..] = Hash::hash(name.as_bytes());
        let slots = calendar.then(|| (u16::from_be_bytes([first, second]) % step..WEEK).step_by(step.into()))?;
        let clocks = grouped::<_, _, Vec<_>>(slots.map(|slot| ((slot / DAY, slot % DAY / HOUR), [slot % HOUR])));
        let daily = grouped::<_, _, Vec<_>>(clocks.into_iter().map(|((weekday, hour), minutes)| ((weekday, minutes), [hour])));
        let weekly = grouped::<_, _, Vec<_>>(daily.into_iter().map(|((weekday, minutes), hours)| ((hours, minutes), [weekday])));
        let recurrences = weekly.into_iter().map(|((hours, minutes), weekdays)| Self {
            weekdays: restricted(weekdays, WEEKDAYS),
            hours: restricted(hours, 0..DAY / HOUR),
            minutes: restricted(minutes, 0..HOUR),
            seconds: vec![0],
            ..Self::default()
        });
        Some(recurrences.collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn schedule_files(&self, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::schedule(self, scheduled),
            Manager::Systemd => systemd::schedule(self, scheduled),
        }
    }

    pub fn schedule_change(&self, scheduled: &ScheduledService, held: &BTreeMap<PathBuf, Entry>, status: Option<&ServiceStatus>) -> Result<Change, ServiceError> {
        let files = self.schedule_files(scheduled)?;
        let modified = self.owned_paths(&scheduled.id).iter().any(|path| held.get(path) != files.get(path));
        Ok(Change::new(scheduled.id.clone(), Action::of(Start::Login, status.map(ServiceStatus::is_armed), modified, false, files)))
    }

    pub async fn plan_schedule(&self, scheduled: &ScheduledService) -> Result<Change, ServiceError> {
        let (held, status) = self.observe_schedule(&scheduled.id).await?;
        self.schedule_change(scheduled, &held, status.as_ref())
    }

    pub async fn plan_schedule_removal(&self, id: ServiceId) -> Result<Change, ServiceError> {
        let (held, status) = self.observe_schedule(&id).await?;
        let paths = self.owned_paths(&id).into_iter().collect::<BTreeSet<_>>();
        let present = paths.iter().any(|path| held.contains_key(path)) || status.is_some_and(|status| status.is_active() || status.enabled == Some(true) || status.process != ProcessState::NotLoaded);
        Ok(Change::new(id, if present { Action::Remove(paths) } else { Action::Unchanged }))
    }

    async fn observe_schedule(&self, id: &ServiceId) -> Result<(BTreeMap<PathBuf, Entry>, Option<ServiceStatus>), ServiceError> {
        let (held, status) = future::join(self.read_units(id.scope, &id.name), self.status(id.scope, &id.name)).await;
        Ok((held?, status?))
    }
}

fn restricted(values: Vec<u16>, every: impl IntoIterator<Item = u16>) -> Vec<u16> { Some(values).filter(|values| !values.iter().copied().eq(every)).unwrap_or_default() }
