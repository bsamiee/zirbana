use core::iter;
use core::ops::Range;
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
use validated::Validated;
use zirbana_document::error::grouped;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::CommandLine;
use zirbana_document::measure::Duration;
use zirbana_document::names::VariableName;
use zirbana_document::process::Start;

use crate::endpoint::{Endpoint, contents, os};
use crate::error::SupervisorError;
use crate::jobs::{Act, Change, File, JobKey, Kind, State, Status, decided, folder, job_path};
use crate::{launchd, systemd};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Schedule<'job> {
    Calendar { patterns: &'job NEVec<Cron>, zone: Option<&'job TimeZone> },
    Interval(Duration),
}

#[derive(Debug)]
pub struct ScheduledJob<'job> {
    pub job: JobKey,
    pub schedule: Schedule<'job>,
    pub command: &'job CommandLine,
    pub env: &'job BTreeMap<VariableName, String>,
    pub cwd: Option<&'job Path>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TimerStatus {
    pub active: bool,
    pub enabled: Option<bool>,
    pub next: Option<Timestamp>,
    pub last: Option<Timestamp>,
    pub last_run: Status,
}

impl TimerStatus {
    #[must_use]
    pub const fn armed(&self) -> bool { self.active && !matches!(self.enabled, Some(false)) }
}

impl From<TimerStatus> for State {
    fn from(timer: TimerStatus) -> Self { if timer.armed() { Self::Loaded } else { Self::Unloaded } }
}

impl ScheduledJob<'_> {
    pub fn files(&self, platform: Os, home: &Path) -> Result<BTreeMap<PathBuf, File>, SupervisorError> { self.rendered(platform, EngineHome::new(self.job.scope, home), false) }

    pub async fn plan(&self, on: Endpoint<'_>, home: &Path) -> Result<Change, SupervisorError> {
        let files = self.files(os(on), home)?;
        let env = (os(on) == Os::Linux && self.env.is_empty()).then(|| EngineHome::new(self.job.scope, home).path(Location::Environment { name: &self.job.name }));
        let (held, timer) = evidence(on, &self.job, files.keys().map(PathBuf::as_path).chain(env.as_deref())).await?;
        Ok(transition(self.job.clone(), files, &held, timer.map(State::from)))
    }

    pub async fn removal(on: Endpoint<'_>, home: &Path, job: JobKey) -> Result<Change, SupervisorError> {
        let (platform, scoped, name) = (os(on), EngineHome::new(job.scope, home), &job.name);
        let paths = match platform {
            Os::Macos => BTreeSet::from([job_path(platform, scoped, name, Start::Login)]),
            Os::Linux => iter::chain(systemd::timer_paths(&folder(platform, scoped), name), [scoped.path(Location::Environment { name })]).collect(),
        };
        let (held, timer) = evidence(on, &job, paths.iter().map(PathBuf::as_path)).await?;
        let present = !held.is_empty() || timer.is_some_and(|timer| timer.active || matches!(timer.enabled, Some(true)) || timer.last_run != Status::Unloaded);
        Ok(Change { job, act: if present { Act::Remove(paths) } else { Act::Unchanged }, upload: None, ready: None })
    }

    pub(crate) fn rendered(&self, platform: Os, home: EngineHome<'_>, background: bool) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
        match platform {
            Os::Macos => launchd::scheduled(self, home, background),
            Os::Linux => systemd::scheduled(self, home, background),
        }
    }

    pub(crate) fn timing<L>(&self, platform: Os, stated: impl Fn(Recurrence) -> Option<L>) -> Result<Either<BTreeSet<L::Item>, core::time::Duration>, SupervisorError>
    where L: IntoIterator<Item: Ord> {
        let lowered = |recurrences: Vec<Recurrence>| recurrences.into_iter().map(&stated).collect::<Option<Vec<_>>>();
        match self.schedule {
            Schedule::Calendar { patterns, zone: _ } => {
                let calendars = patterns.iter().map(|cron| Recurrence::of(cron).and_then(lowered).ok_or_else(|| cron.to_string()));
                let calendars = calendars.collect::<Validated<Vec<_>, _>>().ok().map_err(|refused| SupervisorError::Schedule { platform, patterns: refused })?;
                Ok(Either::Left(calendars.into_iter().flatten().flatten().collect()))
            }
            Schedule::Interval(every) => {
                let every = core::time::Duration::from(every);
                let calendar = Recurrence::every(&self.job.name, every).and_then(lowered);
                Ok(calendar.map_or(Either::Right(every), |rows| Either::Left(rows.into_iter().flatten().collect())))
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

    fn every(name: &str, period: core::time::Duration) -> Option<Vec<Self>> {
        const HOUR: u16 = 60;
        const DAY: u16 = 24 * HOUR;
        const WEEK: u16 = 7 * DAY;
        let step = u16::try_from(period.as_secs() / 60).ok().filter(|&step| core::time::Duration::from_mins(step.into()) == period)?;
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

const WEEKDAYS: Range<u16> = 0..7;

fn restricted(values: Vec<u16>, every: impl IntoIterator<Item = u16>) -> Vec<u16> { Some(values).filter(|values| !values.iter().copied().eq(every)).unwrap_or_default() }

pub async fn status(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Option<TimerStatus>, SupervisorError> {
    match on {
        Endpoint::Here(Os::Macos) => {
            let last_run = crate::jobs::status(on, scope, name).await?.status;
            Ok(Some(TimerStatus { active: last_run != Status::Unloaded, last_run, ..TimerStatus::default() }))
        }
        Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::timed(on, scope, name).await,
    }
}

pub(crate) async fn evidence(on: Endpoint<'_>, JobKey { name, scope }: &JobKey, paths: impl IntoIterator<Item = &Path>) -> Result<(BTreeMap<PathBuf, Vec<u8>>, Option<TimerStatus>), SupervisorError> {
    let (held, timer) = future::join(contents(on, *scope, paths), status(on, *scope, name)).await;
    Ok((held?, timer?))
}

pub(crate) fn transition(job: JobKey, files: BTreeMap<PathBuf, File>, held: &BTreeMap<PathBuf, Vec<u8>>, state: Option<State>) -> Change {
    Change { job, act: decided(Start::Login, state, held.keys().any(|path| !files.contains_key(path) && Kind::of(path) == Some(Kind::Environment)), files, held), upload: None, ready: None }
}
