//! Decisions of the worker: what follows each outcome and the retry delay, the renewals of a lease, the slots of a cron expression in UTC, and the order of shutdown.

use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;

use jiff::Span;
use jiff::civil::{Date, Weekday};
use jiff::tz::Offset;
use proptest::prelude::{ProptestConfig, Strategy as _, any, prop, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::test_runner::FileFailurePersistence;
use rstest::rstest;
use zirbana_worker::{Cron, CronError, Direction, Next, Outcome, Poll, Reason, Retry, Timestamp, WorkerError, next, renewals, shutdown, slot};

#[rstest]
#[case::second_failure(2, Duration::from_secs(300), Duration::from_secs(2))]
#[case::ninth_failure_below_the_cap(9, Duration::from_secs(300), Duration::from_secs(256))]
#[case::ninth_failure_on_the_cap(9, Duration::from_secs(256), Duration::from_secs(256))]
#[case::tenth_failure_past_the_cap(10, Duration::from_secs(300), Duration::from_secs(300))]
#[case::cap_below_a_second(1, Duration::from_millis(500), Duration::from_millis(500))]
#[case::second_failure_under_a_cap_a_nanosecond_past_a_second(2, Duration::new(1, 1), Duration::new(1, 1))]
#[case::cap_of_nothing(1, Duration::ZERO, Duration::ZERO)]
#[case::largest_power_of_two_seconds(64, Duration::MAX, Duration::from_secs(9_223_372_036_854_775_808))]
#[case::first_power_past_every_second(65, Duration::MAX, Duration::MAX)]
#[case::first_power_past_every_second_under_a_cap_just_above_the_last(65, Duration::from_secs(9_223_372_036_854_775_809), Duration::from_secs(9_223_372_036_854_775_809))]
#[case::last_attempt_below_the_most_attempts(u32::MAX - 1, Duration::from_secs(300), Duration::from_secs(300))]
fn retry_delay_doubles_from_one_second_up_to_its_cap(#[case] attempt: u32, #[case] cap: Duration, #[case] want: Duration) -> Result<(), Box<dyn Error>> {
    let retry = Retry { attempts: NonZero::<u32>::MAX, cap };
    assert_eq!(next(&retry, NonZero::try_from(attempt)?, Outcome::Retry { delay: None }), Next::Delayed(want));
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_failure_persistence(FileFailurePersistence::WithSource("proptest-regressions")))]

    /// Attempts drawn mostly where delays still double and across every `u32` below the most attempts, under caps of any length from nothing to the longest a duration holds.
    #[test]
    fn retry_delay_starts_at_one_second_doubles_and_never_falls_or_passes_its_cap(
        [first, second] in prop::array::uniform2(prop_oneof![0_u32..80, 0_u32..u32::MAX - 2].prop_map(|offset| NonZero::<u32>::MIN.saturating_add(offset))),
        cap in prop_oneof![(0_u64..=100_000, 0_u32..1_000_000_000).prop_map(|(seconds, nanoseconds)| Duration::new(seconds, nanoseconds)), any::<Duration>()],
    ) {
        let (earlier, later) = (first.min(second), first.max(second));
        let delays = [NonZero::<u32>::MIN, earlier, earlier.saturating_add(1), later].map(|attempt| next(&Retry { attempts: NonZero::<u32>::MAX, cap }, attempt, Outcome::Retry { delay: None }));
        prop_assert!(
            matches!(delays, [Next::Delayed(start), Next::Delayed(delay), Next::Delayed(following), Next::Delayed(last)]
                if start == Duration::from_secs(1).min(cap) && following == delay.checked_mul(2).map_or(cap, |doubled| doubled.min(cap)) && delay <= last && last <= cap),
            "attempts {earlier} and {later} under {cap:?}: {delays:?}"
        );
    }

    /// Each renewal falls 15 seconds after the one before and before the timeout, the last within 15 seconds of it, and the list reads the same
    /// from either end.
    #[test]
    fn lease_renews_every_fifteen_seconds_until_its_timeout(seconds in prop_oneof![0_u64..=60, 0_u64..=86_400], nanoseconds in 0_u32..1_000_000_000) {
        let (timeout, step) = (Duration::new(seconds, nanoseconds), Duration::from_secs(15));
        let forward = renewals(Some(timeout)).collect::<Vec<_>>();
        let last = forward.iter().try_fold(Duration::ZERO, |previous, &offset| {
            prop_assert!(offset.checked_sub(previous) == Some(step) && offset < timeout, "renewal at {offset:?} after {previous:?} for {timeout:?}");
            Ok(offset)
        })?;
        prop_assert!(last + step >= timeout, "last renewal at {last:?} for {timeout:?}");
        prop_assert!(renewals(Some(timeout)).rev().eq(forward.iter().rev().copied()), "renewals read from the end for {timeout:?}: {forward:?}");
    }

    /// Instants across nearly every year a timestamp holds, under expressions of every field a slot turns on, each beside the UTC dates it names and
    /// the hours and minutes it names on such a date, read against a walk of the UTC calendar a day at a time from the instant and from its slot before.
    #[test]
    fn cron_slot_is_the_nearest_named_minute_of_the_utc_calendar_each_way(
        (expression, named, times) in prop::sample::select(vec![
            ("0 3 * * *", (|_| true) as fn(Date) -> bool, vec![(3_i8, 0_i8)]),
            ("*/15 * * * *", |_| true, (0..24).flat_map(|hour| [0, 15, 30, 45].map(|minute| (hour, minute))).collect()),
            ("0 0 1 JAN *", |date| date.day() == 1 && date.month() == 1, vec![(0, 0)]),
            ("0 9 * * MON", |date| date.weekday() == Weekday::Monday, vec![(9, 0)]),
            // Both day fields stated: a date either names is a slot, as POSIX `crontab` reads them
            ("0 0 15 * MON", |date| date.day() == 15 || date.weekday() == Weekday::Monday, vec![(0, 0)]),
            ("30 */2 1-15 * *", |date| date.day() <= 15, (0..24).step_by(2).map(|hour| (hour, 30)).collect()),
            ("0 0 29 2 *", |date| date.day() == 29 && date.month() == 2, vec![(0, 0)]),
        ]),
        at in (-377_000_000_000_i64..=253_000_000_000, 0_i32..1_000_000_000).prop_map(|(second, nanosecond)| Timestamp::constant(second, nanosecond)),
    ) {
        let cron = expression.parse::<Cron>()?;
        let nearest = |from: Timestamp, direction: Direction| -> Result<Timestamp, jiff::Error> {
            let step = Span::new().days(match direction {
                Direction::Backward => -1,
                Direction::Forward => 1,
            });
            let mut date = Offset::UTC.to_datetime(from).date();
            loop {
                let slots = times.iter().map(|&(hour, minute)| Offset::UTC.to_timestamp(date.at(hour, minute, 0, 0))).collect::<Result<Vec<_>, _>>()?;
                let found = slots.into_iter().filter(|slot| match direction {
                    Direction::Backward => *slot <= from,
                    Direction::Forward => *slot > from,
                });
                if let Some(slot) = found.min_by_key(|slot| slot.duration_since(from).abs()).filter(|_| named(date)) {
                    return Ok(slot);
                }
                date = date.checked_add(step)?;
            }
        };
        let before = nearest(at, Direction::Backward)?;
        for (from, direction) in [(at, Direction::Backward), (at, Direction::Forward), (before, Direction::Backward), (before, Direction::Forward)] {
            prop_assert_eq!(slot(&cron, from, direction)?, nearest(from, direction)?, "{} from {} going {:?}", expression, from, direction);
        }
    }
}

#[rstest]
#[case::completed_on_its_first_attempt(1, Outcome::Completed, Next::Removed)]
#[case::completed_on_its_last_attempt(5, Outcome::Completed, Next::Removed)]
#[case::completed_past_its_attempts(6, Outcome::Completed, Next::Removed)]
#[case::retry_asked_with_zero_delay(1, Outcome::Retry { delay: Some(Duration::ZERO) }, Next::Delayed(Duration::ZERO))]
#[case::retry_asked_below_attempts(1, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, Next::Delayed(Duration::from_secs(10)))]
#[case::retry_asked_past_the_cap(4, Outcome::Retry { delay: Some(Duration::from_mins(10)) }, Next::Delayed(Duration::from_mins(10)))]
#[case::retry_asked_at_attempts(5, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, Next::Dead)]
#[case::retry_asked_past_attempts(6, Outcome::Retry { delay: Some(Duration::from_secs(10)) }, Next::Dead)]
#[case::thrown_on_its_first_attempt(1, Outcome::Retry { delay: None }, Next::Delayed(Duration::from_secs(1)))]
#[case::thrown_one_below_attempts(4, Outcome::Retry { delay: None }, Next::Delayed(Duration::from_secs(8)))]
#[case::thrown_at_attempts(5, Outcome::Retry { delay: None }, Next::Dead)]
#[case::thrown_past_the_default_cap(10, Outcome::Retry { delay: None }, Next::Delayed(Duration::from_mins(5)), Retry { attempts: const { NonZero::new(20).unwrap() }, ..Retry::default() })]
#[case::thrown_with_one_attempt(1, Outcome::Retry { delay: None }, Next::Dead, Retry { attempts: NonZero::<u32>::MIN, ..Retry::default() })]
#[case::thrown_at_the_most_attempts(u32::MAX, Outcome::Retry { delay: None }, Next::Dead, Retry { attempts: NonZero::<u32>::MAX, ..Retry::default() })]
#[case::failed_on_its_first_attempt(1, Outcome::Failed, Next::Dead)]
fn outcome_and_attempt_decide_what_follows(#[case] attempt: u32, #[case] outcome: Outcome, #[case] want: Next, #[case(default)] retry: Retry) -> Result<(), Box<dyn Error>> {
    assert_eq!(next(&retry, NonZero::try_from(attempt)?, outcome), want);
    Ok(())
}

#[rstest]
#[case::timeout_of_two_minutes(Duration::from_mins(2), &[15, 30, 45, 60, 75, 90, 105])]
#[case::timeout_a_nanosecond_past_the_first_renewal(Duration::new(15, 1), &[15])]
#[case::timeout_on_the_first_renewal(Duration::from_secs(15), &[])]
#[case::timeout_a_nanosecond_before_the_first_renewal(Duration::new(14, 999_999_999), &[])]
#[case::timeout_of_nothing(Duration::ZERO, &[])]
fn lease_renews_at_half_its_length_and_never_at_or_after_timeout(#[case] timeout: Duration, #[case] want: &[u64]) {
    assert_eq!(renewals(Some(timeout)).collect::<Vec<_>>(), want.iter().copied().map(Duration::from_secs).collect::<Vec<_>>());
}

/// A day holds 5760 renewals of 15 seconds, the last at 24 hours (decisions 97 and 309).
#[test]
fn lease_with_no_timeout_renews_every_fifteen_seconds_without_stopping() {
    assert_eq!(renewals(None).take(4).collect::<Vec<_>>(), [Duration::from_secs(15), Duration::from_secs(30), Duration::from_secs(45), Duration::from_mins(1)]);
    assert_eq!(renewals(None).nth(5_759), Some(Duration::from_hours(24)));
}

/// `u64::MAX` is a multiple of 15, so the most whole seconds a duration holds is a renewal, and a timeout on them stops one renewal short.
#[rstest]
#[case::no_timeout(None, Duration::from_secs(u64::MAX))]
#[case::longest_timeout(Some(Duration::MAX), Duration::from_secs(u64::MAX))]
#[case::timeout_on_the_most_whole_seconds(Some(Duration::from_secs(u64::MAX)), Duration::from_secs(u64::MAX).saturating_sub(Duration::from_secs(15)))]
fn lease_renews_last_at_the_largest_multiple_of_fifteen_seconds_before_its_timeout(#[case] timeout: Option<Duration>, #[case] last: Duration) {
    assert_eq!(renewals(timeout).next_back(), Some(last), "last renewal under timeout {timeout:?}");
}

#[rstest]
#[case::instant_on_its_slot("0 3 * * *", "2026-11-24T03:00:00Z", Direction::Backward, "2026-11-24T03:00:00Z")]
#[case::nanosecond_before_its_slot("0 3 * * *", "2026-11-24T02:59:59.999999999Z", Direction::Backward, "2026-11-23T03:00:00Z")]
#[case::fraction_past_its_slot("0 3 * * *", "2026-11-24T03:00:00.5Z", Direction::Backward, "2026-11-24T03:00:00Z")]
#[case::next_from_its_slot("0 3 * * *", "2026-11-24T03:00:00Z", Direction::Forward, "2026-11-25T03:00:00Z")]
#[case::next_from_a_nanosecond_past_its_slot("0 3 * * *", "2026-11-24T03:00:00.000000001Z", Direction::Forward, "2026-11-25T03:00:00Z")]
#[case::next_from_a_fraction_before("0 3 * * *", "2026-11-24T02:59:59.999Z", Direction::Forward, "2026-11-24T03:00:00Z")]
#[case::fraction_before_the_epoch("* * * * *", "1969-12-31T23:59:59.5Z", Direction::Backward, "1969-12-31T23:59:00Z")]
#[case::next_from_a_fraction_before_the_epoch("* * * * *", "1969-12-31T23:59:59.5Z", Direction::Forward, "1970-01-01T00:00:00Z")]
#[case::weekday_five_centuries_on("0 9 * * MON", "2526-11-24T00:00:00Z", Direction::Backward, "2526-11-18T09:00:00Z")]
#[case::year_0_leap_day("0 0 29 2 *", "0000-03-01T00:00:00Z", Direction::Backward, "0000-02-29T00:00:00Z")]
#[case::year_0_into_year_1("0 3 * * *", "0000-12-31T23:59:59Z", Direction::Forward, "0001-01-01T03:00:00Z")]
#[case::leap_day_past_year_5000("0 0 29 2 *", "4999-06-01T00:00:00Z", Direction::Forward, "5004-02-29T00:00:00Z")]
#[case::across_the_last_of_400_years_forward("0 3 * * *", "-000001-12-31T23:59:59Z", Direction::Forward, "0000-01-01T03:00:00Z")]
#[case::across_the_first_of_400_years_backward("0 3 * * *", "2000-01-01T00:00:00Z", Direction::Backward, "1999-12-31T03:00:00Z")]
// A leap day falls on a Saturday in 2020 and next in 2048, each leap day five weekdays past the one four years before.
#[case::saturday_leap_day_twenty_eight_years_on("0 0 29 2 +SAT", "2020-03-01T00:00:00Z", Direction::Forward, "2048-02-29T00:00:00Z")]
#[case::last_slot_a_timestamp_holds("0 22 * * *", "9999-12-30T22:00:00.999999999Z", Direction::Backward, "9999-12-30T22:00:00Z")]
#[case::first_slot_a_timestamp_holds("0 2 * * *", "-009999-01-02T01:59:59Z", Direction::Forward, "-009999-01-02T02:00:00Z")]
fn cron_slot_of_an_instant_is_read_in_utc(#[case] expression: &str, #[case] at: Timestamp, #[case] direction: Direction, #[case] want: Timestamp) -> Result<(), Box<dyn Error>> {
    assert_eq!(slot(&expression.parse()?, at, direction)?, want, "`{expression}` from {at} going {direction:?}");
    Ok(())
}

#[rstest]
#[case::forward_a_minute_past_the_last_instant("1 22 * * *", "9999-12-30T22:00:00.999999999Z", Direction::Forward)]
#[case::leap_day_past_the_last_year("0 0 29 2 *", "9999-01-01T00:00:00Z", Direction::Forward)]
#[case::backward_seconds_before_the_first_instant("59 1 * * *", "-009999-01-02T01:59:59Z", Direction::Backward)]
#[case::leap_day_before_the_first_year("0 0 29 2 *", "-009999-01-03T00:00:00Z", Direction::Backward)]
fn cron_slot_past_the_instants_a_timestamp_holds_is_refused_with_its_expression_and_instant(
    #[case] expression: &str,
    #[case] at: Timestamp,
    #[case] direction: Direction,
) -> Result<(), Box<dyn Error>> {
    let got = slot(&expression.parse()?, at, direction);
    assert_matches!(&got, Err(WorkerError::SlotRange { expression: refused, at: from, source: _ }) if refused == expression && *from == at, "{expression} from {at} going {direction:?}");
    Ok(())
}

#[rstest]
#[case::seconds_field("0 0 3 * * *", 6)]
#[case::four_fields("0 3 * *", 4)]
#[case::nickname("@daily", 1)]
#[case::empty_text("", 0)]
#[case::blank_text("   ", 0)]
fn cron_expression_of_other_than_five_fields_is_refused_with_its_text_and_count(#[case] expression: &str, #[case] count: usize) {
    let got = expression.parse::<Cron>();
    assert_matches!(&got, Err(WorkerError::Fields { expression: refused, count: counted }) if refused == expression && *counted == count, "`{expression}` of {count} fields");
}

#[rstest]
#[case::illegal_character("0 3 * * $", |source: &CronError| matches!(source, CronError::IllegalCharacters(_)))]
#[case::minute_past_its_range("60 * * * *", |source: &CronError| matches!(source, CronError::ComponentError(_)))]
#[case::date_no_month_holds("0 0 31 4 *", |source: &CronError| matches!(source, CronError::TimeSearchLimitExceeded))]
fn invalid_or_slotless_cron_expression_is_refused_with_its_text_and_cause(#[case] expression: &str, #[case] kind: fn(&CronError) -> bool) {
    let got = expression.parse::<Cron>();
    assert_matches!(&got, Err(WorkerError::Cron { expression: refused, source }) if refused == expression && kind(source), "`{expression}`");
}

#[rstest]
#[case::nothing_running_at_its_start(Duration::from_secs(30), Duration::ZERO, &[], vec![])]
#[case::nothing_running_inside_its_grace(Duration::from_secs(30), Duration::from_secs(10), &[], vec![])]
#[case::nothing_running_past_its_grace(Duration::from_secs(30), Duration::from_secs(45), &[], vec![])]
#[case::work_running_at_its_start(Duration::from_secs(30), Duration::ZERO, &["17"], _)]
#[case::work_running_a_nanosecond_before_its_grace_ends(Duration::from_secs(30), Duration::new(29, 999_999_999), &["17", "18"], _)]
#[case::work_running_as_its_grace_ends(Duration::from_secs(30), Duration::from_secs(30), &["18", "17"], vec!["17", "18"])]
#[case::work_running_past_its_grace(Duration::from_secs(30), Duration::from_mins(2), &["17"], vec!["17"])]
#[case::work_running_under_no_grace(Duration::ZERO, Duration::ZERO, &["17"], vec!["17"])]
fn shutdown_hands_out_nothing_until_its_grace_ends_then_cancels_what_runs_and_ends_last(
    #[case] grace: Duration,
    #[case] elapsed: Duration,
    #[case] running: &[&str],
    #[case(opt)] cancelled: Option<Vec<&str>>,
) -> Result<(), String> {
    let got = shutdown(grace, elapsed, running.iter().copied().map(String::from)).collect::<Vec<_>>();
    let ended = match got.as_slice() {
        [] => None,
        [cancels @ .., Poll::Shutdown] => {
            let mut ids = cancels
                .iter()
                .map(|poll| match poll {
                    Poll::Cancel { id, reason: Reason::Shutdown } => Ok(id.as_str()),
                    other => Err(format!("a cancel by shutdown before the shutdown, got {other:?}")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            ids.sort_unstable();
            Some(ids)
        }
        [.., last] => return Err(format!("the shutdown last, got {last:?}")),
    };
    assert_eq!(ended, cancelled, "{running:?} at {elapsed:?} of {grace:?}, cancels in any order");
    Ok(())
}
