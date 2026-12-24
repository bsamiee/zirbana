use core::assert_matches;

use croner::{CronError, YEAR_LOWER_LIMIT, YEAR_UPPER_LIMIT};
use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::{Offset, TimeZone};
use jiff::{Span, Timestamp};
use proptest::prelude::{Strategy, prop, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use zirbana_jobs::{Cron, DstRule, ScheduleError};
use zirbana_jobs_tests::Failed;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Slots {
    newest: Option<DateTime>,
    following: Option<DateTime>,
}

impl Slots {
    fn held(cron: &Cron, at: Timestamp) -> Self { Self { newest: cron.newest(at).map(|slot| Offset::UTC.to_datetime(slot)), following: cron.following(at).map(|slot| Offset::UTC.to_datetime(slot)) } }

    fn walked(named: fn(Date) -> bool, times: &[(i8, i8)], at: Timestamp) -> Self {
        let from = Offset::UTC.to_datetime(at);
        let nearest = |forward: bool| {
            let step = if forward { 1 } else { -1 };
            from.date().series(Span::new().days(step)).take(8 * 366).take_while(|day| (YEAR_LOWER_LIMIT..=YEAR_UPPER_LIMIT).contains(&i32::from(day.year()))).filter(|&day| named(day)).find_map(
                |day| {
                    let slots = times.iter().map(move |&(hour, minute)| day.at(hour, minute, 0, 0));
                    let ahead = slots.filter(move |&slot| (slot > from) == forward);
                    ahead.min_by_key(move |slot| slot.duration_since(from).abs())
                },
            )
        };
        Self { newest: nearest(false), following: nearest(true) }
    }
}

#[derive(Clone, Debug)]
struct Calendar(&'static str, fn(Date) -> bool, Vec<(i8, i8)>);

// --- [TESTS] ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn slot_is_the_nearest_named_minute_of_the_utc_calendar_each_way(
        Calendar(expression, named, times) in prop::sample::select(vec![
            Calendar("0 3 * * *", |_| true, vec![(3, 0)]),
            Calendar("*/15 * * * *", |_| true, (0..24).flat_map(|hour| [0, 15, 30, 45].map(|minute| (hour, minute))).collect()),
            Calendar("0 0 1 JAN *", |date| date.day() == 1 && date.month() == 1, vec![(0, 0)]),
            Calendar("0 9 * * MON", |date| date.weekday() == Weekday::Monday, vec![(9, 0)]),
            Calendar("0 0 15 * MON", |date| date.day() == 15 || date.weekday() == Weekday::Monday, vec![(0, 0)]),
            Calendar("30 */2 1-15 * *", |date| date.day() <= 15, (0..24).step_by(2).map(|hour| (hour, 30)).collect()),
            Calendar("0 0 29 2 *", |date| date.day() == 29 && date.month() == 2, vec![(0, 0)]),
        ]),
        at in (-61_851_600_000_i64..=95_617_411_200, 0_i32..1_000_000_000)
            .prop_map(|(second, nanosecond)| Timestamp::constant(second, nanosecond)),
    ) {
        let walked = Slots::walked(named, &times, at);
        prop_assert_ne!(walked.newest, None, "the independent calendar has a slot before {} for {}", at, expression);
        prop_assert_eq!(Slots::held(&expression.parse::<Cron>()?, at), walked, "{} each way from {}", expression, at);
    }
}

#[rstest]
#[case::exact_slot("0 3 * * *", "2026-01-16T04:00:00+01:00", "2026-01-16T03:00:00Z", Some("2026-01-17T03:00:00Z"))]
#[case::a_nanosecond_before("0 3 * * *", "2026-01-16T02:59:59.999999999Z", "2026-01-15T03:00:00Z", Some("2026-01-16T03:00:00Z"))]
#[case::weekday_or_day_of_month("0 0 15 * MON", "2026-06-15T00:00:00Z", "2026-06-15T00:00:00Z", Some("2026-06-22T00:00:00Z"))]
#[case::day_of_month_on_a_non_monday("0 0 15 * MON", "2026-07-15T00:00:00Z", "2026-07-15T00:00:00Z", Some("2026-07-20T00:00:00Z"))]
#[case::daily_nickname("@daily", "2026-01-16T10:00:00Z", "2026-01-16T00:00:00Z", Some("2026-01-17T00:00:00Z"))]
#[case::non_leap_century("0 0 29 FEB *", "2100-02-28T23:59:59Z", "2096-02-29T00:00:00Z", Some("2104-02-29T00:00:00Z"))]
#[case::end_of_cron_calendar("0 0 29 2 *", "5000-12-31T23:00:00Z", "4996-02-29T00:00:00Z", None)]
fn scheduled_slots_include_the_current_minute_and_keep_the_next_strictly_future(
    #[case] expression: &str,
    #[case] at: &str,
    #[case] previous: &str,
    #[case] following: Option<&str>,
) -> Result<(), Failed> {
    let cron = expression.parse::<Cron>()?;
    let parse = |instant: &str| instant.parse::<Timestamp>().map_err(std::io::Error::other);
    let from = parse(at)?;
    let next = following.map(parse).transpose()?;
    assert_eq!((cron.newest(from), cron.following(from)), (Some(parse(previous)?), next), "`{expression}` from {at}");
    Ok(())
}

#[rstest]
#[case::between_two_values("0,,5 3 * * *")]
#[case::after_the_last_value("0 3 * * 1,")]
fn list_with_an_empty_element_is_refused_with_its_text(#[case] expression: &str) {
    let expected = "Empty field or list entry.";
    assert_matches!(
        expression.parse::<Cron>(),
        Err(ScheduleError::Expression { expression: refused, source: CronError::ComponentError(message) }) if refused == expression && message == expected,
        "empty list item in `{expression}`",
    );
}

#[rstest]
#[case::seconds_field("0 0 3 * * *")]
#[case::year_field("0 3 * * * 2030")]
fn expressions_with_seconds_or_a_year_are_refused_with_their_parser_cause(#[case] expression: &str) {
    assert_matches!(expression.parse::<Cron>(), Err(ScheduleError::Expression { expression: refused, source: CronError::InvalidPattern(_) }) if refused == expression, "`{expression}`");
}

#[test]
fn expression_no_date_holds_is_refused_with_its_text() {
    assert_matches!("0 0 31 4 *".parse::<Cron>(), Err(ScheduleError::Expression { expression, source: CronError::TimeSearchLimitExceeded }) if expression == "0 0 31 4 *");
}

#[rstest]
#[case::spring_gap("30 2 * * *", "2026-03-07T07:31:00Z", ["2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z"])]
#[case::autumn_fold("30 1 * * *", "2026-10-31T05:31:00Z", ["2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z"])]
#[case::spring_interval("*/30 * * * *", "2026-03-08T06:29:00Z", ["2026-03-08T06:30:00Z", "2026-03-08T07:00:00Z"])]
#[case::autumn_interval("*/30 * * * *", "2026-11-01T05:15:00Z", ["2026-11-01T05:30:00Z", "2026-11-01T06:00:00Z"])]
fn zoned_occurrences_follow_fixed_and_interval_rules(#[case] expression: &str, #[case] after: &str, #[case] expected: [&str; 2]) -> Result<(), Failed> {
    let zone = TimeZone::posix("EST5EDT,M3.2.0/2,M11.1.0/2").map_err(std::io::Error::other)?;
    let cron = Cron::new(expression, zone, DstRule::default())?;
    let parse = |instant: &str| instant.parse::<Timestamp>().map_err(std::io::Error::other);
    let after = parse(after)?;
    let [first_text, second_text] = expected;
    let (first, second) = (parse(first_text)?, parse(second_text)?);
    assert_eq!((cron.following(after), cron.following(first), cron.newest(first)), (Some(first), Some(second), Some(first)), "schedule `{expression}` crosses the offset change");
    Ok(())
}

#[rstest]
#[case::utc("0 3 * * *", Ok(TimeZone::UTC), DstRule::SingleValue, "0 3 * * *")]
#[case::utc_with_a_rule("0 3 * * *", Ok(TimeZone::UTC), DstRule::All, "0 3 * * * [UTC] all")]
#[case::offset("*/30 * * * *", Ok(TimeZone::fixed(Offset::constant(-5))), DstRule::SingleValue, "*/30 * * * * [-05:00]")]
#[case::zone_with_a_rule("30 1 * * 1-5", TimeZone::posix("EST5EDT,M3.2.0/2,M11.1.0/2"), DstRule::NoWildcard, "30 1 * * 1-5 [EST5EDT,M3.2.0,M11.1.0] no-wildcard")]
fn the_text_of_a_schedule_reads_back_as_the_same_schedule(#[case] expression: &str, #[case] zone: Result<TimeZone, jiff::Error>, #[case] dst: DstRule, #[case] text: &str) -> Result<(), Failed> {
    let cron = Cron::new(expression, zone.map_err(std::io::Error::other)?, dst)?;
    assert_eq!((cron.to_string().as_str(), text.parse::<Cron>()?), (text, cron));
    Ok(())
}
