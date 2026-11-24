//! Decisions of the worker: what follows each outcome and the retry delay, the renewals of a lease, and the slots of a cron expression in UTC.
#![feature(default_field_values)]

use core::error::Error;
use core::num::NonZero;

use croner::Direction;
use croner::errors::CronError;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Strategy, any, prop, prop_assert, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_worker::{Cron, LEASE, Next, Outcome, Retry, WorkerError, next, renewals, slot};

#[rstest]
#[case::first_failure(1, 300, 1)]
#[case::second_failure(2, 300, 2)]
#[case::third_failure(3, 300, 4)]
#[case::ninth_failure_below_the_cap(9, 300, 256)]
#[case::tenth_failure_past_the_cap(10, 300, 300)]
#[case::cap_between_two_doublings(4, 5, 5)]
#[case::largest_power_of_two_seconds(63, i64::MAX, 4_611_686_018_427_387_904)]
#[case::first_power_past_every_second(64, i64::MAX, i64::MAX)]
#[case::first_power_past_every_second_under_a_cap_just_above_the_last(64, 4_611_686_018_427_387_905, 4_611_686_018_427_387_905)]
#[case::last_attempt_below_the_most_attempts(u32::MAX - 1, 300, 300)]
fn retry_delay_doubles_from_one_second_up_to_its_cap(#[case] attempt: u32, #[case] cap: i64, #[case] want: i64) -> Result<(), Box<dyn Error>> {
    let retry = Retry { attempts: NonZero::<u32>::MAX, cap: SignedDuration::from_secs(cap) };
    assert_eq!(next(&retry, NonZero::try_from(attempt)?, Outcome::Retry(None)), Next::Delayed(SignedDuration::from_secs(want)));
    Ok(())
}

/// Attempts drawn mostly where delays still double, and across every `u32` below the most attempts beside them.
fn attempts() -> impl Strategy<Value = NonZero<u32>> { prop_oneof![1_u32..=80, 1_u32..u32::MAX - 1].prop_filter_map("an attempt counts from one", NonZero::new) }

/// Caps of whole seconds, a negative one among them, where every delay is that cap.
fn caps() -> impl Strategy<Value = SignedDuration> { prop_oneof![0_i64..=100_000, any::<i64>()].prop_map(SignedDuration::from_secs) }

/// The delay `next` gives a thrown retry at `attempt` under `cap`, with attempts to spare.
fn thrown(attempt: NonZero<u32>, cap: SignedDuration) -> Option<SignedDuration> {
    match next(&Retry { attempts: NonZero::<u32>::MAX, cap }, attempt, Outcome::Retry(None)) {
        Next::Delayed(delay) => Some(delay),
        Next::Removed | Next::Dead => None,
    }
}

proptest! {
    #[test]
    fn retry_delay_never_falls_as_attempts_rise_and_never_passes_its_cap(first in attempts(), second in attempts(), cap in caps()) {
        let delays = thrown(first.min(second), cap).zip(thrown(first.max(second), cap));
        prop_assert!(delays.is_some_and(|(earlier, later)| earlier <= later && later <= cap));
    }

    #[test]
    fn retry_delay_below_its_cap_doubles_into_the_next(attempt in attempts(), cap in caps()) {
        let delays = attempt.checked_add(1).and_then(|following| thrown(attempt, cap).zip(thrown(following, cap)));
        prop_assert!(delays.is_some_and(|(delay, following)| delay >= cap || following == delay.checked_mul(2).map_or(cap, |doubled| doubled.min(cap))));
    }
}

#[rstest]
#[case::completed_on_its_first_attempt(Retry { .. }, 1, Outcome::Completed, Next::Removed)]
#[case::completed_on_its_last_attempt(Retry { .. }, 5, Outcome::Completed, Next::Removed)]
#[case::retry_asked_below_attempts(Retry { .. }, 1, Outcome::Retry(Some(SignedDuration::from_secs(10))), Next::Delayed(SignedDuration::from_secs(10)))]
#[case::retry_asked_past_the_cap(Retry { .. }, 4, Outcome::Retry(Some(SignedDuration::from_mins(10))), Next::Delayed(SignedDuration::from_mins(10)))]
#[case::retry_asked_at_attempts(Retry { .. }, 5, Outcome::Retry(Some(SignedDuration::from_secs(10))), Next::Dead)]
#[case::retry_asked_past_attempts(Retry { .. }, 6, Outcome::Retry(Some(SignedDuration::from_secs(10))), Next::Dead)]
#[case::thrown_on_its_first_attempt(Retry { .. }, 1, Outcome::Retry(None), Next::Delayed(SignedDuration::from_secs(1)))]
#[case::thrown_at_attempts(Retry { .. }, 5, Outcome::Retry(None), Next::Dead)]
#[case::thrown_past_the_default_cap(Retry { attempts: const { NonZero::new(20).unwrap() }, .. }, 10, Outcome::Retry(None), Next::Delayed(SignedDuration::from_mins(5)))]
#[case::thrown_with_one_attempt(Retry { attempts: NonZero::<u32>::MIN, .. }, 1, Outcome::Retry(None), Next::Dead)]
#[case::failed_on_its_first_attempt(Retry { .. }, 1, Outcome::Failed, Next::Dead)]
fn outcome_and_attempt_decide_what_follows(#[case] retry: Retry, #[case] attempt: u32, #[case] outcome: Outcome, #[case] want: Next) -> Result<(), Box<dyn Error>> {
    assert_eq!(next(&retry, NonZero::try_from(attempt)?, outcome), want);
    Ok(())
}

#[rstest]
#[case::no_timeout_renews_on(None, &[15_000, 30_000, 45_000, 60_000, 75_000])]
#[case::timeout_of_two_minutes(Some(120_000), &[15_000, 30_000, 45_000, 60_000, 75_000, 90_000, 105_000])]
#[case::timeout_past_the_first_renewal(Some(15_001), &[15_000])]
#[case::timeout_on_the_first_renewal(Some(15_000), &[])]
#[case::timeout_before_the_first_renewal(Some(10_000), &[])]
#[case::timeout_of_nothing(Some(0), &[])]
fn lease_renews_at_half_its_length_and_never_at_or_after_timeout(#[case] timeout: Option<i64>, #[case] want: &[i128]) {
    let offsets = renewals(timeout.map(SignedDuration::from_millis)).take(5_000).map(|offset| offset.as_millis()).collect::<Vec<_>>();
    assert_eq!(offsets.get(..want.len()), Some(want));
    assert_eq!(offsets.len(), timeout.map_or(5_000, |_| want.len()));
}

proptest! {
    #[test]
    fn lease_is_held_from_start_to_timeout_with_no_lapse(timeout in (0_i64..=86_400_000).prop_map(SignedDuration::from_millis)) {
        let held = renewals(Some(timeout)).try_fold(SignedDuration::ZERO, |start, offset| (offset > start && offset - start < LEASE && offset < timeout).then_some(offset));
        prop_assert!(held.is_some_and(|last| last + LEASE >= timeout));
    }
}

#[rstest]
#[case::instant_on_its_slot("0 3 * * *", "2026-11-24T03:00:00Z", Direction::Backward, "2026-11-24T03:00:00Z")]
#[case::second_before_its_slot("0 3 * * *", "2026-11-24T02:59:59Z", Direction::Backward, "2026-11-23T03:00:00Z")]
#[case::fraction_past_its_slot("0 3 * * *", "2026-11-24T03:00:00.5Z", Direction::Backward, "2026-11-24T03:00:00Z")]
#[case::instant_written_with_an_offset("0 3 * * *", "2026-11-24T03:30:00+05:00", Direction::Backward, "2026-11-23T03:00:00Z")]
#[case::next_from_its_slot("0 3 * * *", "2026-11-24T03:00:00Z", Direction::Forward, "2026-11-25T03:00:00Z")]
#[case::next_from_a_fraction_before("0 3 * * *", "2026-11-24T02:59:59.999Z", Direction::Forward, "2026-11-24T03:00:00Z")]
#[case::quarter_hour_before("*/15 * * * *", "2026-11-24T10:07:00Z", Direction::Backward, "2026-11-24T10:00:00Z")]
#[case::quarter_hour_after("*/15 * * * *", "2026-11-24T10:07:00Z", Direction::Forward, "2026-11-24T10:15:00Z")]
#[case::month_start_before("0 0 1 * *", "2026-02-28T23:59:00Z", Direction::Backward, "2026-02-01T00:00:00Z")]
#[case::month_start_after("0 0 1 * *", "2026-02-28T23:59:00Z", Direction::Forward, "2026-03-01T00:00:00Z")]
#[case::weekday_before("0 9 * * MON", "2026-11-24T00:00:00Z", Direction::Backward, "2026-11-23T09:00:00Z")]
#[case::weekday_after("0 9 * * MON", "2026-11-24T00:00:00Z", Direction::Forward, "2026-11-30T09:00:00Z")]
#[case::last_year_croner_searches("0 3 * * *", "5000-12-31T12:00:00Z", Direction::Backward, "5000-12-31T03:00:00Z")]
#[case::first_year_croner_searches("0 3 * * *", "0001-01-01T00:00:00Z", Direction::Forward, "0001-01-01T03:00:00Z")]
fn cron_slot_of_an_instant_is_read_in_utc(#[case] expression: &str, #[case] at: &str, #[case] direction: Direction, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(slot(&expression.parse()?, at.parse()?, direction)?, want.parse::<Timestamp>()?);
    Ok(())
}

#[rstest]
#[case::first_instant_past_the_last_year("0 3 * * *", "5001-01-01T00:00:00Z", Direction::Backward)]
#[case::last_instant_before_the_first_year("0 3 * * *", "0000-12-31T23:59:59Z", Direction::Forward)]
#[case::far_past_the_last_year("0 3 * * *", "9999-12-30T00:00:00Z", Direction::Backward)]
#[case::far_before_the_first_year("0 3 * * *", "-009999-01-03T00:00:00Z", Direction::Forward)]
#[case::next_leap_day_past_the_last_year("0 0 29 2 *", "4999-06-01T00:00:00Z", Direction::Forward)]
fn cron_slot_outside_the_years_croner_searches_is_refused_with_its_expression_and_instant(#[case] expression: &str, #[case] at: &str, #[case] direction: Direction) -> Result<(), Box<dyn Error>> {
    let at = at.parse::<Timestamp>()?;
    assert!(
        matches!(slot(&expression.parse()?, at, direction), Err(WorkerError::Slot { expression: refused, at: from, source: CronError::TimeSearchLimitExceeded }) if refused == expression && from == at)
    );
    Ok(())
}

/// Instants through the year 4000, short of the year 5000 where croner ends a search.
fn instants() -> impl Strategy<Value = Timestamp> {
    (0_i64..=64_060_588_800, 0_i32..1_000_000_000).prop_filter_map("an instant jiff holds", |(second, nanosecond)| Timestamp::new(second, nanosecond).ok())
}

/// Expressions of every field a slot turns on: an hour, a step of minutes, a day of the month, a weekday, a range, and a leap day.
const EXPRESSIONS: &[&str] = &["0 3 * * *", "*/15 * * * *", "0 0 1 * *", "0 9 * * MON", "30 */2 1-15 * *", "0 0 29 2 *"];

proptest! {
    #[test]
    fn cron_slots_enclose_an_instant_with_no_slot_between(
        expression in prop::sample::select(EXPRESSIONS),
        at in instants(),
    ) {
        let cron = expression.parse::<Cron>()?;
        let (before, after) = (slot(&cron, at, Direction::Backward)?, slot(&cron, at, Direction::Forward)?);
        prop_assert!(before <= at && at < after);
        prop_assert_eq!(slot(&cron, before, Direction::Forward)?, after);
    }
}

#[rstest]
#[case::seconds_field("0 0 3 * * *", |source: &CronError| matches!(source, CronError::InvalidPattern(_)))]
#[case::four_fields("0 3 * *", |source: &CronError| matches!(source, CronError::InvalidPattern(_)))]
#[case::minute_past_its_range("60 3 * * *", |source: &CronError| matches!(source, CronError::ComponentError(_)))]
#[case::empty_text("", |source: &CronError| matches!(source, CronError::EmptyPattern))]
#[case::date_no_month_holds("0 0 31 4 *", |source: &CronError| matches!(source, CronError::TimeSearchLimitExceeded))]
fn refused_cron_expression_names_its_text_and_the_parser_error(#[case] expression: &str, #[case] kind: fn(&CronError) -> bool) {
    assert!(matches!(expression.parse::<Cron>(), Err(WorkerError::Cron { expression: refused, source }) if refused == expression && kind(&source)));
}
