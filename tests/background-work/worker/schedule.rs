use core::assert_matches;

use croner::CronError;
use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::Offset;
use jiff::{Span, Timestamp};
use proptest::prelude::{Strategy as _, prop, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use zirbana_worker::{Cron, WorkerError};

// --- [MODELS] --------------------------------------------------------------------------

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
            from.date().series(Span::new().days(step)).take(3000).take_while(|day| (1..=5000).contains(&day.year())).filter(|&day| named(day)).find_map(|day| {
                let slots = times.iter().map(move |&(hour, minute)| day.at(hour, minute, 0, 0));
                let ahead = slots.filter(move |&slot| (slot > from) == forward);
                ahead.min_by_key(move |slot| slot.duration_since(from).abs())
            })
        };
        Self { newest: nearest(false), following: nearest(true) }
    }
}

// --- [CASES]

proptest! {
    #[test]
    fn slot_is_the_nearest_named_minute_of_the_utc_calendar_each_way(
        (expression, named, times) in prop::sample::select(vec![
            ("0 3 * * *", (|_| true) as fn(Date) -> bool, vec![(3_i8, 0_i8)]),
            ("*/15 * * * *", |_| true, (0..24).flat_map(|hour| [0, 15, 30, 45].map(|minute| (hour, minute))).collect()),
            ("0 0 1 JAN *", |date| date.day() == 1 && date.month() == 1, vec![(0, 0)]),
            ("0 9 * * MON", |date| date.weekday() == Weekday::Monday, vec![(9, 0)]),
            ("0 0 15 * MON", |date| date.day() == 15 || date.weekday() == Weekday::Monday, vec![(0, 0)]),
            ("30 */2 1-15 * *", |date| date.day() <= 15, (0..24).step_by(2).map(|hour| (hour, 30)).collect()),
            ("0 0 29 2 *", |date| date.day() == 29 && date.month() == 2, vec![(0, 0)]),
        ]),
        at in (-61_851_600_000_i64..=95_617_411_200, 0_i32..1_000_000_000).prop_map(|(second, nanosecond)| Timestamp::constant(second, nanosecond)),
    ) {
        let walked = Slots::walked(named, &times, at);
        prop_assert_ne!(walked.newest, None, "a slot of {} before {}", expression, at);
        prop_assert_eq!(Slots::held(&expression.parse::<Cron>()?, at), walked, "{} each way from {}", expression, at);
    }
}

#[rstest]
#[case::leap_day_after_the_last_leap_year_croner_searches("4996-03-01T00:00:00Z")]
fn leap_day_slot_past_the_years_croner_searches_is_absent_each_way(#[case] at: Timestamp) -> Result<(), WorkerError> {
    let walked = Slots::walked(|date| date.day() == 29 && date.month() == 2, &[(0, 0)], at);
    assert_ne!(walked.newest, None, "a leap day before {at}");
    assert_eq!(Slots::held(&"0 0 29 2 *".parse::<Cron>()?, at), walked, "each leap day's midnight either way from {at}");
    Ok(())
}

#[rstest]
#[case::past_the_last_year_croner_searches("2026-01-01T00:00:00Z", "5000-12-31T23:00:00Z")]
fn slot_past_the_years_croner_searches_is_absent(#[case] start: Timestamp, #[case] at: Timestamp) -> Result<(), WorkerError> {
    let cron = "0 0 * * *".parse::<Cron>()?;
    assert_eq!((cron.following(start).is_some(), cron.following(at)), (true, None), "the next midnight from {start}, then from {at}");
    Ok(())
}

#[rstest]
#[case::between_two_values("0,,5 3 * * *")]
#[case::after_the_last_value("0 3 * * 1,")]
fn list_with_an_empty_element_is_refused_with_its_text(#[case] expression: &str) {
    assert_matches!(expression.parse::<Cron>(), Err(WorkerError::EmptyElement { expression: refused }) if refused == expression, "`{expression}`");
}

#[rstest]
#[case::seconds_field("0 0 3 * * *")]
#[case::year_field("0 3 * * * 2030")]
fn expression_of_other_than_five_fields_is_refused_by_its_parser(#[case] expression: &str) {
    assert_matches!(expression.parse::<Cron>(), Err(WorkerError::Cron { expression: refused, source: CronError::InvalidPattern(_) }) if refused == expression, "`{expression}`");
}

#[test]
fn expression_no_date_holds_is_refused_with_its_text() {
    assert_matches!("0 0 31 4 *".parse::<Cron>(), Err(WorkerError::Cron { expression, source: CronError::TimeSearchLimitExceeded }) if expression == "0 0 31 4 *");
}
