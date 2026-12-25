use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::path::Path;

use croner::{Cron, Direction};
use itertools::{Itertools, iproduct};
use jiff::civil::{Date, DateTime, date};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, ToSpan};
use nonempty_collections::NEVec;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use serde::Deserialize;
use serde_json::Value;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Field, Manager, Schedule, Service, ServiceError};

use super::fixtures::{home, property_list, service, services};

// --- [FIXTURES] ------------------------------------------------------------------------

const STARTS: usize = 12;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Row {
    month: Option<i8>,
    day: Option<i8>,
    weekday: Option<i8>,
    hour: Option<i8>,
    minute: Option<i8>,
}

impl Row {
    fn falls_on(&self, date: Date) -> bool {
        let is_dated = self.month.is_none_or(|month| month == date.month()) && self.day.is_none_or(|day| day == date.day());
        self.weekday.map_or(is_dated, |weekday| weekday == date.weekday().to_sunday_zero_offset() || (self.day.is_some() && is_dated))
    }
}

fn export(schedule: Schedule) -> Service { Service { schedule: Some(schedule), restart: Restart::Never, ..service("export", Scope::User, &["/opt/bin/export"]) } }

fn calendar(patterns: &[String], zone: Option<TimeZone>) -> Result<Schedule, Box<dyn Error>> {
    let patterns = patterns.iter().map(|pattern| pattern.parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
    Ok(Schedule::Calendar { patterns: NEVec::try_from_vec(patterns).ok_or("a calendar has a pattern")?, zone })
}

fn job(schedule: Schedule) -> Result<Value, Box<dyn Error>> {
    property_list(&services(Manager::Launchd, Path::new(home(Manager::Launchd))).files(&export(schedule))?, "/Users/dev/Library/LaunchAgents/example.export.plist")
}

fn starts(job: &Value, from: DateTime) -> Result<Vec<DateTime>, Box<dyn Error>> {
    const LONGEST: usize = (STARTS + 1) * 366;
    let rows = serde_json::from_value::<Vec<Row>>(job.get("StartCalendarInterval").ok_or("the job has no calendar")?.clone())?;
    let days = from.date().series(1.day()).take(LONGEST).map(|date| (date, rows.iter().filter(|row| row.falls_on(date)).collect::<Vec<_>>())).filter(|(_, due)| !due.is_empty());
    let minutes = days.flat_map(|(date, due)| {
        let clock = iproduct!(0..24_i8, 0..60_i8).filter(move |&(hour, minute)| due.iter().any(|row| row.hour.is_none_or(|stated| stated == hour) && row.minute.is_none_or(|stated| stated == minute)));
        clock.map(move |(hour, minute)| date.at(hour, minute, 0, 0))
    });
    Ok(minutes.filter(|minute| *minute >= from).take(STARTS).collect())
}

fn compared(patterns: &[String], from: DateTime) -> Result<[Vec<DateTime>; 2], Box<dyn Error>> {
    let stated = patterns.iter().map(|pattern| Ok(pattern.parse::<Cron>()?.iter_from(from, Direction::Forward).take(STARTS).collect::<Vec<_>>())).collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    Ok([starts(&job(calendar(patterns, None)?)?, from)?, stated.into_iter().flatten().sorted().dedup().take(STARTS).collect()])
}

fn patterns() -> impl Strategy<Value = Vec<String>> {
    let clock = (select(vec!["0", "7", "*/20", "3,41"]), select(vec!["*", "0", "5,22", "9-17/4"]));
    let days = prop_oneof![
        (select(vec!["*", "1", "28", "31", "*/10", "13,27"]), select(vec!["*", "1,7", "4-6", "12"])).prop_map(|(day, month)| format!("{day} {month} *")),
        (select(vec!["*", "1", "*/10"]), select(vec!["MON", "6,0", "1-5"])).prop_map(|(day, weekday)| format!("{day} * {weekday}")),
    ];
    vec((clock, days).prop_map(|((minute, hour), day)| format!("{minute} {hour} {day}")), 1..4)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(96))]
fn launchd_starts_a_job_at_the_times_its_patterns_state(#[strategy = patterns()] patterns: Vec<String>, #[strategy = 0..1_461 * 1_440_i64] minute: i64) {
    let from = date(2023, 1, 1).at(0, 0, 0, 0).checked_add(SignedDuration::from_mins(minute))?;
    let [started, stated] = compared(&patterns, from).map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(started, stated);
}

#[test]
fn launchd_starts_a_job_on_every_day_of_a_month_that_february_is_part_of() -> Result<(), Box<dyn Error>> {
    let [started, stated] = compared(&["0 9 * 2 *".to_owned()], date(2024, 2, 25).at(0, 0, 0, 0))?;
    assert_eq!(started, stated);
    Ok(())
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn an_interval_passes_between_any_two_starts(#[strategy = prop_oneof![select(vec![1_u32, 5, 45, 90, 420, 1_440, 10_080]), 1..10_081_u32]] minutes: u32) {
    let gaps = || -> Result<_, Box<dyn Error>> {
        let job = job(Schedule::Interval(Duration::from_mins(minutes.into())))?;
        match job.get("StartInterval") {
            Some(seconds) => Ok(vec![SignedDuration::from_secs(seconds.as_i64().ok_or("an interval counts seconds")?)]),
            None => Ok(starts(&job, date(2024, 2, 25).at(0, 0, 0, 0))?.into_iter().tuple_windows().map(|(start, next)| next.duration_since(start)).dedup().collect()),
        }
    };
    let gaps = gaps().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(gaps, [SignedDuration::from_mins(minutes.into())]);
}

#[rstest]
#[case::seconds(Manager::Launchd, "30 7 5 * * *")]
#[case::year(Manager::Launchd, "0 7 5 * * * 2028")]
#[case::day_counted_from_the_end(Manager::Launchd, "7 5 L * *")]
#[case::nearest_weekday(Manager::Launchd, "7 5 15W * *")]
#[case::last_weekday_of_its_name(Manager::Launchd, "7 5 * * 5L")]
#[case::weekday_only_on_a_day(Manager::Launchd, "7 5 13 * +FRI")]
#[case::weekday_of_a_month(Manager::Launchd, "7 5 * 3 MON")]
#[case::leap_day(Manager::Launchd, "7 5 29 2 *")]
#[case::nearest_weekday_of_a_day_short_months_lack(Manager::Systemd, "7 5 31W * *")]
#[case::day_no_year_has(Manager::Systemd, "7 5 30 2 *")]
fn a_pattern_its_manager_cannot_state_is_refused_by_name(#[case] manager: Manager, #[case] pattern: &str) -> Result<(), Box<dyn Error>> {
    let stated = calendar(&["7 5 * * *", pattern].map(str::to_owned), None)?;
    let refused = services(manager, Path::new(home(manager))).files(&export(stated));
    assert_matches!(refused, Err(ServiceError::Unsupported { field: Field::Schedule, found, .. }) if found == pattern);
    Ok(())
}

#[rstest]
#[case::none_under_launchd(Manager::Launchd, Duration::ZERO)]
#[case::none_under_systemd(Manager::Systemd, Duration::ZERO)]
#[case::part_of_a_second_under_launchd(Manager::Launchd, Duration::from_millis(1_500))]
fn an_interval_its_manager_cannot_count_is_refused(#[case] manager: Manager, #[case] every: Duration) {
    let refused = services(manager, Path::new(home(manager))).files(&export(Schedule::Interval(every)));
    assert_matches!(refused, Err(ServiceError::Unsupported { field: Field::Schedule, .. }));
}

#[rstest]
#[case::beside_the_clock_of_the_host(Manager::Launchd, TimeZone::UTC)]
#[case::without_a_name(Manager::Systemd, TimeZone::fixed(Offset::constant(-5)))]
fn a_zone_its_manager_cannot_follow_is_refused(#[case] manager: Manager, #[case] zone: TimeZone) -> Result<(), Box<dyn Error>> {
    let stated = calendar(&["7 5 * * *".to_owned()], Some(zone))?;
    assert_matches!(services(manager, Path::new(home(manager))).files(&export(stated)), Err(ServiceError::Unsupported { field: Field::TimeZone, .. }));
    Ok(())
}
