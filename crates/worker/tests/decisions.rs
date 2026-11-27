use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};

use croner::{CronError, Direction};
use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::Offset;
use jiff::{Span, Timestamp};
use proptest::prelude::{Strategy as _, prop, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use zirbana_worker::{Attempts, Cause, Cron, Next, Outcome, Poll, Reason, Retry, Time, WorkerError, next, renewals, shutdown, slot};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RETRY]

#[rstest]
#[case::completed_past_its_attempts("6", Outcome::Completed, Next::Removed)]
#[case::failed_below_its_attempts("1", Outcome::Failed, Next::Dead(Cause::Failed))]
#[case::diverged_below_its_attempts("1", Outcome::Diverged, Next::Dead(Cause::Diverged))]
#[case::thrown_one_below_its_attempts("4", Outcome::Retry { delay: None }, Next::Delayed(Duration::from_secs(8)))]
#[case::thrown_at_its_attempts("5", Outcome::Retry { delay: None }, Next::Dead(Cause::Attempts))]
#[case::asked_above_its_cap("4", Outcome::Retry { delay: Time::new(Duration::from_mins(10)) }, Next::Delayed(Duration::from_mins(10)))]
#[case::asked_at_its_attempts("5", Outcome::Retry { delay: Time::new(Duration::from_secs(10)) }, Next::Dead(Cause::Attempts))]
#[case::thrown_past_its_cap("10", Outcome::Retry { delay: None }, Next::Delayed(Duration::from_mins(5)), Retry { attempts: const { Attempts::new(20).unwrap() }, ..Retry::default() })]
#[case::thrown_past_64_doublings("65", Outcome::Retry { delay: None }, Next::Delayed(Duration::from_mins(5)), Retry { attempts: const { Attempts::new(100).unwrap() }, ..Retry::default() })]
fn outcome_and_attempt_decide_what_follows(#[case] attempt: NonZero<u32>, #[case] outcome: Outcome, #[case] want: Next, #[case(default)] retry: Retry) {
    assert_eq!(next(&retry, attempt, outcome), want, "{outcome:?} on attempt {attempt} under {retry:?}");
}

// --- [RENEWAL]

#[rstest]
#[case::two_minutes(Some(Duration::from_mins(2)), &[15, 30, 45, 60, 75, 90, 105], Some(105))]
#[case::on_the_first_renewal(Some(Duration::from_secs(15)), &[], None)]
#[case::a_nanosecond_past_the_first_renewal(Some(Duration::new(15, 1)), &[15], Some(15))]
#[case::no_timeout(None, &[15, 30, 45, 60, 75, 90, 105, 120], Some(u64::MAX))]
fn lease_renews_every_fifteen_seconds_strictly_before_its_timeout(#[case] timeout: Option<Duration>, #[case] first: &[u64], #[case] last: Option<u64>) {
    let got = renewals(timeout).take(8).collect::<Vec<_>>();
    assert_eq!(got, first.iter().copied().map(Duration::from_secs).collect::<Vec<_>>(), "first renewals under {timeout:?}");
    assert_eq!(renewals(timeout).next_back(), last.map(Duration::from_secs), "last renewal under {timeout:?}");
}

// --- [CRON]

proptest! {
    #[test]
    fn cron_slot_is_the_nearest_named_minute_of_the_utc_calendar_each_way(
        (expression, named, times) in prop::sample::select(vec![
            ("0 3 * * *", (|_| true) as fn(Date) -> bool, vec![(3_i8, 0_i8)]),
            ("*/15 * * * *", |_| true, (0..24).flat_map(|hour| [0, 15, 30, 45].map(|minute| (hour, minute))).collect()),
            ("0 0 1 JAN *", |date| date.day() == 1 && date.month() == 1, vec![(0, 0)]),
            ("0 9 * * MON", |date| date.weekday() == Weekday::Monday, vec![(9, 0)]),
            ("0 0 15 * MON", |date| date.day() == 15 || date.weekday() == Weekday::Monday, vec![(0, 0)]),
            ("30 */2 1-15 * *", |date| date.day() <= 15, (0..24).step_by(2).map(|hour| (hour, 30)).collect()),
            ("0 0 29 2 *", |date| date.day() == 29 && date.month() == 2, vec![(0, 0)]),
        ]),
        at in (-377_000_000_000_i64..=253_000_000_000, 0_i32..1_000_000_000).prop_map(|(second, nanosecond)| Timestamp::constant(second, nanosecond)),
    ) {
        let cron = expression.parse::<Cron>()?;
        let times = &times;
        let nearest = |from: DateTime, direction: Direction| {
            let step = match direction {
                Direction::Backward => -1,
                Direction::Forward => 1,
            };
            from.date().series(Span::new().days(step)).filter(move |day| named(*day)).find_map(move |day| {
                let slots = times.iter().map(move |&(hour, minute)| day.at(hour, minute, 0, 0));
                let ahead = slots.filter(move |slot| match direction {
                    Direction::Backward => *slot <= from,
                    Direction::Forward => *slot > from,
                });
                ahead.min_by_key(move |slot| slot.duration_since(from).abs())
            })
        };
        let before = nearest(Offset::UTC.to_datetime(at), Direction::Backward).map(|previous| Offset::UTC.to_timestamp(previous)).transpose()?;
        prop_assert_ne!(before, None, "a slot of {} before {}", expression, at);
        for (from, direction) in iter::chain([at], before).flat_map(|start| [(start, Direction::Backward), (start, Direction::Forward)]) {
            let got = slot(&cron, from, direction).map(|found| Offset::UTC.to_datetime(found));
            prop_assert_eq!(got, nearest(Offset::UTC.to_datetime(from), direction), "{} from {} going {:?}", expression, from, direction);
        }
    }
}

#[rstest]
#[case::backward_across_the_first_of_400_years("0 3 * * *", "2000-01-01T00:00:00Z", Direction::Backward, Some("1999-12-31T03:00:00Z"))]
#[case::last_slot_a_timestamp_holds("0 22 * * *", "9999-12-30T22:00:00.999999999Z", Direction::Backward, Some("9999-12-30T22:00:00Z"))]
#[case::forward_past_the_last_instant("1 22 * * *", "9999-12-30T22:00:00.999999999Z", Direction::Forward, None)]
#[case::backward_before_the_first_instant("59 1 * * *", "-009999-01-02T01:59:59Z", Direction::Backward, None)]
fn cron_slot_at_the_ends_of_the_calendar_is_read_in_utc(#[case] cron: Cron, #[case] at: Timestamp, #[case] direction: Direction, #[case] want: Option<&str>) -> Result<(), jiff::Error> {
    let want = want.map(str::parse::<Timestamp>).transpose()?;
    assert_eq!(slot(&cron, at, direction), want, "{cron:?} from {at} going {direction:?}");
    Ok(())
}

#[rstest]
#[case::seconds_field("0 0 3 * * *", 6)]
#[case::nickname("@daily", 1)]
fn cron_expression_of_other_than_five_fields_is_refused_with_its_count(#[case] expression: &str, #[case] count: usize) {
    assert_matches!(expression.parse::<Cron>(), Err(WorkerError::Fields { expression: refused, count: counted }) if refused == expression && counted == count, "`{expression}`");
}

#[rstest]
#[case::between_two_values("0,,5 3 * * *")]
#[case::after_the_last_value("0 3 * * 1,")]
fn cron_list_with_an_empty_element_is_refused_with_its_text(#[case] expression: &str) {
    assert_matches!(expression.parse::<Cron>(), Err(WorkerError::Element { expression: refused }) if refused == expression, "`{expression}`");
}

#[test]
fn cron_expression_no_date_holds_is_refused_with_its_text() {
    assert_matches!("0 0 31 4 *".parse::<Cron>(), Err(WorkerError::Cron { expression, source: CronError::TimeSearchLimitExceeded }) if expression == "0 0 31 4 *");
}

// --- [SHUTDOWN]

#[rstest]
#[case::nothing_running(Duration::from_secs(30), Duration::ZERO, &[], 0, &[None])]
#[case::running_a_nanosecond_before_its_grace_ends(Duration::from_secs(30), Duration::new(29, 999_999_999), &["17"], 0, &[])]
#[case::running_as_its_grace_ends(Duration::from_secs(30), Duration::from_secs(30), &["17", "18"], 0, &[Some("17"), Some("18"), None])]
#[case::answered_beside_one_running_as_its_grace_ends(Duration::from_secs(30), Duration::from_secs(30), &["17"], 1, &[Some("17")])]
fn shutdown_cancels_what_runs_once_its_grace_ends_and_ends_once_no_completion_is_owed(
    #[case] grace: Duration,
    #[case] elapsed: Duration,
    #[case] running: &[&str],
    #[case] owed: usize,
    #[case] want: &[Option<&str>],
) {
    let got = shutdown(grace, elapsed, running.iter().copied().map(String::from), owed).collect::<Vec<_>>();
    let answers = got
        .iter()
        .map(|poll| match poll {
            Poll::Cancel { id, reason: Reason::Shutdown } => Some(Some(id.as_str())),
            Poll::Shutdown => Some(None),
            Poll::Cancel { id: _, reason: Reason::Timeout } | Poll::Work(_) => None,
        })
        .collect::<Option<Vec<_>>>();
    assert_eq!(answers.as_deref(), Some(want), "{running:?} with {owed} owed at {elapsed:?} of {grace:?}: {got:?}");
}
