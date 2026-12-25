use core::iter;
use core::num::NonZero;
use core::ops::{Range, RangeInclusive};
use core::time::Duration;
use std::collections::BTreeSet;

use croner::time::{days_in_month, is_leap_year};
use croner::{Cron, CronPattern, Weekday};
use itertools::{Either, Itertools, iproduct};
use jiff::tz::TimeZone;
use nonempty_collections::NEVec;
use sha2::{Digest, Sha256};

use crate::errors::{ServiceError, duration};
use crate::manager::ServiceManager;
use crate::service::grouped;
use crate::supervision::{Field, Period};

// --- [VALUES] --------------------------------------------------------------------------

const WEEKDAYS: Range<u16> = 0..7;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub timing: Timing,
    pub within: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Timing {
    Calendar { patterns: NEVec<Cron>, zone: Option<TimeZone> },
    Interval(Period),
}

impl Timing {
    pub(crate) fn rows<Rows>(&self, manager: &ServiceManager, name: &str, stated: impl Fn(Recurrence) -> Option<Rows>) -> Result<BTreeSet<Rows::Item>, ServiceError>
    where Rows: IntoIterator<Item: Ord> {
        let events = match self {
            Self::Calendar { patterns, .. } => patterns.iter().map(|cron| (cron.to_string(), Recurrence::of(cron))).collect(),
            Self::Interval(period) => vec![(duration((*period).into()), Some(Recurrence::every(name, *period)))],
        };
        let lowered = |recurrences: Vec<Recurrence>| recurrences.into_iter().map(&stated).collect::<Option<Vec<_>>>();
        let (rows, unsupported): (Vec<_>, Vec<_>) = events.into_iter().map(|(text, held)| held.and_then(lowered).ok_or(text)).partition_result();
        unsupported.is_empty().ok_or_else(|| manager.unsupported(name, Field::Schedule, unsupported.join(", ")))?;
        Ok(rows.into_iter().flatten().flatten().collect())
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
        const YEARS: RangeInclusive<u16> = 1_970..=2_199;
        let CronPattern { seconds, minutes, hours, months, years, .. } = pattern;
        let is_leap = |year: u16| is_leap_year(year.into());
        let (years, months) = (years.values().into_iter().filter(|year| YEARS.contains(year)).collect::<Vec<_>>(), months.values());
        let lengths = years.iter().copied().unique_by(|&year| is_leap(year));
        let dates = iproduct!(lengths, months.iter().copied(), 1_u16..=31, WEEKDAYS).filter_map(|(year, month, day, weekday)| {
            let matched = pattern.day_match(year.into(), month.into(), day.into(), Weekday::from_days_from_sunday(weekday.into())).ok()?;
            let length = u16::try_from(days_in_month(year.into(), month.into())).ok()?;
            let places = [
                (Anchor { .. }, day),
                (Anchor { month: Some(month), .. }, day),
                (Anchor { from_end: true, .. }, length + 1 - day),
                (Anchor { month: Some(month), leap: Some(is_leap(year)), .. }, day),
            ];
            Some((matched, places.map(|(anchor, place)| (anchor, place, weekday))))
        });
        let (held, missed): (Vec<_>, Vec<_>) = dates.partition_map(|(matched, places)| if matched { Either::Left(places) } else { Either::Right(places) });
        let missed = missed.into_iter().flatten().collect::<BTreeSet<_>>();
        let places = iter::chain((0..3).map(|anchor| anchor..=anchor), iter::once(0..=3))
            .find_map(|anchors| held.iter().map(|date| date.get(anchors.clone())?.iter().find(|&place| !missed.contains(place))).collect::<Option<BTreeSet<_>>>())?;
        let longest = iter::chain(held.iter().flatten(), &missed).map(|&(_, day, _)| day).max()?;
        let days = grouped::<_, _, BTreeSet<_>>(places.into_iter().map(|&(anchor, day, weekday)| ((anchor, day), [weekday])));
        let rows = grouped::<_, _, BTreeSet<_>>(days.iter().map(|(&(anchor, _), weekdays)| {
            let shared = days.iter().filter(|((other, _), on)| *other == anchor && on.is_superset(weekdays)).map(|(&(_, day), _)| day);
            let span = restricted(shared.collect(), 1..=longest);
            let Anchor { month, leap, from_end } = anchor;
            ((leap, from_end && !span.is_empty(), span, weekdays), month.map_or_else(|| months.clone(), |month| vec![month]))
        }));
        let [hours, minutes, seconds] = [hours, minutes, seconds].map(|unit| restricted(unit.values(), unit.min..=unit.max));
        let clock = Self { hours, minutes, seconds, ..Self::default() };
        let recurrences = rows.into_iter().map(|((leap, from_end, span, weekdays), within)| Self {
            years: restricted(years.iter().copied().filter(|&year| leap.is_none_or(|leap| leap == is_leap(year))).collect(), YEARS),
            months: restricted(within.into_iter().collect(), 1..=12),
            days: span,
            from_end,
            weekdays: restricted(weekdays.iter().copied().collect(), WEEKDAYS),
            ..clock.clone()
        });
        Some(recurrences.collect::<Vec<_>>()).filter(|recurrences| !recurrences.is_empty())
    }

    fn every(name: &str, period: Period) -> Vec<Self> {
        const HOUR: u16 = 60;
        const DAY: u16 = 24 * HOUR;
        const WEEK: u16 = 7 * DAY;
        let step = period.minutes();
        let [first, second, ..] = Sha256::digest(name.as_bytes()).0;
        let slots = (u16::from_be_bytes([first, second]) % step..WEEK).step_by(NonZero::<usize>::from(step).get());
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
        recurrences.collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Anchor {
    month: Option<u16> = None,
    leap: Option<bool> = None,
    from_end: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn restricted(values: Vec<u16>, every: impl IntoIterator<Item = u16>) -> Vec<u16> { Some(values).filter(|values| !values.iter().copied().eq(every)).unwrap_or_default() }
