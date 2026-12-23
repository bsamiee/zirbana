use core::iter;
use core::ops::Range;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use croner::time::{days_in_month, is_leap_year};
use croner::{Cron, CronPattern, Weekday};
use futures::future;
use hmac_sha256::Hash;
use itertools::{Either, Itertools, iproduct};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use nonempty_collections::NEVec;

use crate::errors::{Field, ServiceError};
use crate::manager::{Manager, ServiceManager};
use crate::plan::{Action, Change, action};
use crate::service::{File, FileKind, Scope, ServiceId, Start, grouped};
use crate::status::ProcessState;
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduleStatus {
    pub active: bool,
    pub enabled: Option<bool>,
    pub next: Option<Timestamp>,
    pub last: Option<Timestamp>,
    pub last_run: ProcessState,
}

impl ScheduleStatus {
    #[must_use]
    pub const fn is_armed(&self) -> bool { self.active && !matches!(self.enabled, Some(false)) }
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
    pub fn schedule_files(&self, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::property_list::schedule(self, scheduled),
            Manager::Systemd => systemd::unit_file::schedule(self, scheduled),
        }
    }

    pub async fn plan_schedule(&self, scheduled: &ScheduledService) -> Result<Change, ServiceError> {
        let files = self.schedule_files(scheduled)?;
        let environment = (self.manager == Manager::Systemd).then(|| self.environment_path(&scheduled.id));
        let (held, status) = self.observe_schedule(&scheduled.id, files.keys().map(PathBuf::as_path).chain(environment.as_deref())).await?;
        let stale = held.keys().any(|path| !files.contains_key(path) && FileKind::of(path) == Some(FileKind::Environment));
        let changed = stale || files.iter().any(|(path, file)| held.get(path) != Some(&file.bytes));
        Ok(Change { service: scheduled.id.clone(), action: action(Start::Login, status.map(|status| status.is_armed()), changed, files), upload: None, readiness: None })
    }

    pub async fn plan_schedule_removal(&self, id: ServiceId) -> Result<Change, ServiceError> {
        let paths = match self.manager {
            Manager::Launchd => BTreeSet::from([self.unit_path(&id, Start::Login)]),
            Manager::Systemd => systemd::timer_paths(self, &id).into_iter().chain([self.environment_path(&id)]).collect(),
        };
        let (held, status) = self.observe_schedule(&id, paths.iter().map(PathBuf::as_path)).await?;
        let present = !held.is_empty() || status.is_some_and(|status| status.active || status.enabled == Some(true) || status.last_run != ProcessState::NotLoaded);
        Ok(Change { service: id, action: if present { Action::Remove(paths) } else { Action::Unchanged }, upload: None, readiness: None })
    }

    pub async fn schedule_status(&self, scope: Scope, name: &str) -> Result<Option<ScheduleStatus>, ServiceError> {
        match self.manager {
            Manager::Launchd => {
                let last_run = self.status(scope, name).await?.process;
                Ok(Some(ScheduleStatus { active: last_run != ProcessState::NotLoaded, last_run, ..ScheduleStatus::default() }))
            }
            Manager::Systemd => systemd::manager::schedule(self, scope, name).await,
        }
    }

    #[must_use]
    pub fn schedule_paths(&self, id: &ServiceId) -> Vec<PathBuf> {
        match self.manager {
            Manager::Launchd => vec![self.unit_path(id, Start::Login)],
            Manager::Systemd => systemd::timer_paths(self, id).into(),
        }
    }

    async fn observe_schedule(&self, id: &ServiceId, paths: impl IntoIterator<Item = &Path>) -> Result<(BTreeMap<PathBuf, Vec<u8>>, Option<ScheduleStatus>), ServiceError> {
        let (held, status) = future::join(self.machine.read_all(paths, id.scope.into()), self.schedule_status(id.scope, &id.name)).await;
        Ok((held?, status?))
    }
}

fn restricted(values: Vec<u16>, every: impl IntoIterator<Item = u16>) -> Vec<u16> { Some(values).filter(|values| !values.iter().copied().eq(every)).unwrap_or_default() }
