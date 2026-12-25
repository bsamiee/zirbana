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
use serde_json::Value;
use zirbana_service_manager::supervision::{Period, Restart, Scope};
use zirbana_service_manager::{Field, Manager, Schedule, Service, ServiceError, Timing};

use super::fixtures::{home, property_list, service, services};

// --- [FIXTURES] ------------------------------------------------------------------------

const STARTS: usize = 12;

fn export(timing: Timing) -> Service {
    Service { schedule: Some(Schedule { timing, within: Duration::from_mins(5) }), restart: Restart::Never, ..service("export", Scope::User, &["/opt/bin/export"]) }
}

fn calendar(patterns: &[impl AsRef<str>], zone: Option<TimeZone>) -> Result<Timing, Box<dyn Error>> {
    let patterns = patterns.iter().map(|pattern| pattern.as_ref().parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
    Ok(Timing::Calendar { patterns: NEVec::try_from_vec(patterns).ok_or("a calendar has a pattern")?, zone })
}

fn job(timing: Timing) -> Result<Value, Box<dyn Error>> {
    property_list(&services(Manager::Launchd, Path::new(home(Manager::Launchd))).files(&export(timing))?, "/Users/dev/Library/LaunchAgents/example.export.plist")
}

fn starts(job: &Value, from: DateTime) -> Result<Vec<DateTime>, Box<dyn Error>> {
    const LONGEST: usize = (STARTS + 1) * 366;
    let rows = job.get("StartCalendarInterval").and_then(Value::as_array).ok_or("the job has no calendar")?;
    let holds = |row: &Value, key: &str, value: i8, (above, first): (&str, i8)| row.get(key).map_or_else(|| row.get(above).is_none() || value == first, |stated| *stated == value);
    let falls = |row: &Value, day: Date| {
        let is_dated = holds(row, "Month", day.month(), ("Year", 1)) && holds(row, "Day", day.day(), ("Month", 1));
        row.get("Weekday").map_or(is_dated, |weekday| *weekday == day.weekday().to_sunday_zero_offset() || (row.get("Day").is_some() && is_dated))
    };
    let days = from.date().series(1.day()).take(LONGEST).map(|day| (day, rows.iter().filter(|row| falls(row, day)).collect::<Vec<_>>())).filter(|(_, due)| !due.is_empty());
    let minutes = days.flat_map(|(day, due)| {
        let clock = iproduct!(0..24_i8, 0..60_i8).filter(move |&(hour, minute)| due.iter().any(|row| holds(row, "Hour", hour, ("Day", 0)) && holds(row, "Minute", minute, ("Hour", 0))));
        clock.map(move |(hour, minute)| day.at(hour, minute, 0, 0))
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
    let [started, stated] = compared(&patterns, from).map_err(|failure| match failure.to_string() {
        refused if refused.contains(" calendar entries, more than ") => TestCaseError::reject(refused),
        failed => TestCaseError::fail(failed),
    })?;
    prop_assert_eq!(started, stated);
}

#[test]
fn an_interval_passes_between_any_two_starts_across_the_end_of_a_week() -> Result<(), Box<dyn Error>> {
    for period in (0..=u16::MAX).filter_map(Period::from_mins) {
        let started = starts(&job(Timing::Interval(period))?, date(2024, 2, 25).at(0, 0, 0, 0))?;
        let gaps = started.into_iter().tuple_windows().map(|(start, next)| next.duration_since(start)).dedup().collect::<Vec<_>>();
        assert_eq!(gaps, [SignedDuration::try_from(Duration::from(period))?]);
    }
    Ok(())
}

#[rstest]
#[case::seconds(Manager::Launchd, calendar(&["30 7 5 * * *"], None), Field::Schedule)]
#[case::day_counted_from_the_end(Manager::Launchd, calendar(&["7 5 L * *"], None), Field::Schedule)]
#[case::weekday_only_on_a_day(Manager::Launchd, calendar(&["7 5 13 * +FRI"], None), Field::Schedule)]
#[case::weekday_of_a_month(Manager::Launchd, calendar(&["7 5 * 3 MON"], None), Field::Schedule)]
#[case::leap_day(Manager::Launchd, calendar(&["7 5 29 2 *"], None), Field::Schedule)]
#[case::more_entries_than_launchd_reads_at_once(Manager::Launchd, calendar(&["* * * 12 *"], None), Field::Schedule)]
#[case::february_with_its_leap_day(Manager::Launchd, calendar(&["0 9 * 2 *"], None), Field::Schedule)]
#[case::day_no_year_has(Manager::Systemd, calendar(&["7 5 30 2 *"], None), Field::Schedule)]
#[case::zone_beside_the_clock_of_the_host(Manager::Launchd, calendar(&["7 5 * * *"], Some(TimeZone::UTC)), Field::TimeZone)]
#[case::zone_without_a_name(Manager::Systemd, calendar(&["7 5 * * *"], Some(TimeZone::fixed(Offset::constant(-5)))), Field::TimeZone)]
fn a_schedule_its_manager_cannot_state_is_refused(#[case] manager: Manager, #[case] timing: Result<Timing, Box<dyn Error>>, #[case] want: Field) -> Result<(), Box<dyn Error>> {
    let refused = services(manager, Path::new(home(manager))).files(&export(timing?));
    assert_matches!(refused, Err(ServiceError::Unsupported { field, .. }) if field == want);
    Ok(())
}
