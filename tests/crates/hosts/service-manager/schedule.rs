use core::{assert_matches, error::Error, time::Duration};
use std::path::Path;

use croner::{Cron, Direction};
use itertools::{Itertools, iproduct};
use jiff::civil::{Date, DateTime, date};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, ToSpan};
use nonempty_collections::{NEVec, nev};
use proptest::test_runner::{Config, TestCaseError};
use proptest::{collection::vec, strategy::Strategy};
use proptest::{prop_assert_eq, prop_oneof, property_test};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_service_manager::supervision::{Period, Restart, Scope, Stop};
use zirbana_service_manager::{Field, Manager, Schedule, Service, ServiceError, Timing, Trigger};

use super::fixtures::{HOURLY, home, property_list, service, services};

// --- [FIXTURES] ------------------------------------------------------------------------

const STARTS: usize = 6;

const DAYS: usize = (STARTS + 1) * 366;

fn export(timing: Timing) -> Service {
    Service { trigger: Trigger::Schedule { schedule: Schedule { timing, within: Duration::from_mins(5) }, .. }, ..service("export", Scope::User, &["/opt/bin/export"]) }
}

fn calendar(pattern: &str, zone: Option<TimeZone>) -> Result<Timing, Box<dyn Error>> { Ok(Timing::Calendar { patterns: nev![pattern.parse()?], zone }) }

fn job(timing: Timing) -> Result<Value, Box<dyn Error>> {
    let files = services(Manager::Launchd, Path::new("/Users/dev")).files(&export(timing))?;
    property_list(&files, "/Users/dev/Library/LaunchAgents/example.export.plist")
}

fn starts(job: &Value, from: DateTime) -> Result<Vec<DateTime>, Box<dyn Error>> {
    let rows = job.get("StartCalendarInterval").and_then(Value::as_array).ok_or("the job has no calendar")?;
    let holds = |row: &Value, key: &str, value: i8| {
        let (above, first) = match key {
            "Day" => ("Month", 1),
            "Hour" => ("Day", 0),
            "Minute" => ("Hour", 0),
            _ => ("Year", 1),
        };
        row.get(key).map_or_else(|| row.get(above).is_none() || value == first, |expected| *expected == value)
    };
    let falls = |row: &Value, day: Date| {
        let is_moved = (row.get("Month"), row.get("Day")) == (Some(&json!(2)), Some(&json!(29))) && !day.in_leap_year() && (day.month(), day.day()) == (4, 1);
        let is_dated = is_moved || holds(row, "Month", day.month()) && holds(row, "Day", day.day());
        row.get("Weekday").map_or(is_dated, |weekday| *weekday == day.weekday().to_sunday_zero_offset() || (row.get("Day").is_some() && is_dated))
    };
    let times = |row: &Value, day: Date| {
        let [hours, minutes] = [("Hour", 24), ("Minute", 60)].map(|(key, end)| (0..end).filter(|value| holds(row, key, *value)).collect::<Vec<_>>());
        iproduct!(hours, minutes).map(move |(hour, minute)| day.at(hour, minute, 0, 0))
    };
    let dates = match job.get("ProgramArguments").and_then(Value::as_array).map(Vec::as_slice) {
        Some([_, first, _, second, _, dates, ..]) if first == "-e" && second == "-e" => dates.as_str(),
        _ => None,
    };
    let runs = |start: &DateTime| {
        let units = [start.month(), start.day(), start.weekday().to_sunday_zero_offset(), start.hour(), start.minute()];
        dates.is_none_or(|dates| dates.split('|').any(|date| date.split(' ').zip_eq(units).all(|(expected, unit)| expected == r"\d+" || expected.parse() == Ok(unit))))
    };
    let days = from.date().series(1.day()).take(DAYS);
    let started = days.flat_map(|day| rows.iter().filter(move |row| falls(row, day)).flat_map(move |row| times(row, day)).sorted().dedup());
    Ok(started.filter(|start| *start >= from && runs(start)).take(STARTS).collect())
}

fn compared(patterns: &[String], from: DateTime) -> Result<[Vec<DateTime>; 2], Box<dyn Error>> {
    let crons = patterns.iter().map(|pattern| pattern.parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
    let end = from.date().checked_add(i64::try_from(DAYS)?.days())?;
    let expected = crons.iter().flat_map(|cron| cron.iter_from(from, Direction::Forward).take(STARTS)).filter(|start| start.date() < end);
    let expected = expected.sorted().dedup().take(STARTS).collect::<Vec<_>>();
    let timing = Timing::Calendar { patterns: NEVec::try_from_vec(crons).ok_or("a calendar has a pattern")?, zone: None };
    Ok([starts(&job(timing)?, from)?, expected])
}

fn patterns() -> impl Strategy<Value = Vec<String>> {
    let dated = r"(0|7|\*/20|3,41) (\*|0|5,22|9-17/4) (\*|1|28|31|\*/10|13,27) (\*|1,7|4-6|12) \*";
    let leap = r"(0|7|3,41) (0|5,22|9-17/4) (\*|29|1,29|27-29) (\*|2|2-4) \*";
    vec(prop_oneof![dated, leap, r"(0|7|\*/20|3,41) (\*|0|5,22|9-17/4) (\*|1|\*/10) \* (MON|6,0|1-5)"], 1..4)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(48))]
fn launchd_starts_a_job_at_the_times_its_patterns_state(#[strategy = patterns()] patterns: Vec<String>, #[strategy = 0..1_461 * 1_440_i64] minute: i64) {
    let from = date(2023, 1, 1).at(0, 0, 0, 0).checked_add(SignedDuration::from_mins(minute))?;
    let [started, expected] = compared(&patterns, from).map_err(|failure| match failure.to_string() {
        refused if refused.contains(" calendar entries, more than ") => TestCaseError::reject(refused),
        failed => TestCaseError::fail(failed),
    })?;
    prop_assert_eq!(started, expected);
}

#[test]
fn an_interval_passes_between_any_two_starts_across_the_end_of_a_week() -> Result<(), Box<dyn Error>> {
    let sunday = date(2024, 3, 3).at(0, 0, 0, 0);
    for period in (0..=u16::MAX).filter_map(Period::from_mins) {
        let job = job(Timing::Interval(period))?;
        let name = job.get("Label").and_then(Value::as_str).ok_or("the job has no label")?;
        let interval = SignedDuration::try_from(Duration::from(period))?;
        let started = starts(&job, sunday.checked_sub(interval)?)?;
        let first = started.get(1).ok_or("no start in the new week")?.duration_since(sunday);
        let gaps = started.into_iter().tuple_windows().map(|(start, next)| next.duration_since(start)).dedup().collect::<Vec<_>>();
        assert_eq!((first, gaps), (SignedDuration::try_from(period.offset(name))?, vec![interval]), "{period:?}");
    }
    Ok(())
}

#[rstest]
#[case::seconds(Manager::Launchd, calendar("30 7 5 * * *", None), Field::Schedule)]
#[case::day_counted_from_the_end(Manager::Launchd, calendar("7 5 L * *", None), Field::Schedule)]
#[case::weekday_of_a_month(Manager::Launchd, calendar("7 5 * 3 MON", None), Field::Schedule)]
#[case::more_entries_than_launchd_reads_at_once(Manager::Launchd, calendar("* * * 12 *", None), Field::Schedule)]
#[case::zone_beside_the_clock_of_the_host(Manager::Launchd, calendar("7 5 * * *", Some(TimeZone::UTC)), Field::TimeZone)]
#[case::zone_without_a_name(Manager::Systemd, calendar("7 5 * * *", Some(TimeZone::fixed(Offset::constant(-5)))), Field::TimeZone)]
fn a_schedule_its_manager_cannot_state_is_refused(#[case] manager: Manager, #[case] timing: Result<Timing, Box<dyn Error>>, #[case] want: Field) -> Result<(), Box<dyn Error>> {
    let refused = services(manager, Path::new(home(manager))).files(&export(timing?));
    assert_matches!(refused, Err(ServiceError::Unsupported { field, .. }) if field == want);
    Ok(())
}

#[rstest]
#[case::kept_running(Trigger::Continuous { restart: Restart::OnFailure, .. }, &["/opt/bin/export"], json!([true, {"SuccessfulExit": false}, 1, "backup"]))]
#[case::on_a_schedule(
    Trigger::Schedule { schedule: Schedule { timing: Timing::Interval(HOURLY), within: Duration::from_millis(1_500) }, retries: true }, &["1.5", "/opt/bin/export"],
    json!([false, {"SuccessfulExit": false, "AfterInitialDemand": true}, 1, "backup"])
)]
fn a_job_starts_repeats_and_ends_as_its_service_states(#[case] trigger: Trigger, #[case] words: &[&str], #[case] want: Value) -> Result<(), Box<dyn Error>> {
    let (user, stop) = (Some("backup".to_owned()), Stop { signal: None, within: Duration::ZERO });
    let declared = Service { trigger, user, stop, ..service("export", Scope::System, &["/opt/bin/export"]) };
    let files = services(Manager::Launchd, Path::new("/Users/dev")).files(&declared)?;
    let list = property_list(&files, "/Library/LaunchDaemons/example.export.plist")?;
    assert_eq!(serde_json::to_value(["RunAtLoad", "KeepAlive", "ExitTimeOut", "UserName"].map(|key| list.get(key)))?, want);
    let command = list.get("ProgramArguments").and_then(Value::as_array).ok_or("the job has no command")?;
    assert!(command.iter().filter_map(Value::as_str).collect::<Vec<_>>().ends_with(words), "{command:?}");
    Ok(())
}
