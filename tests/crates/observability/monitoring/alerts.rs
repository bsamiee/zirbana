use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::alerts::{Bound, BurnRateRule, ThresholdRule};
use zirbana_monitoring::probes::CheckResult;

use crate::objectives::PROBE;

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);
const ABOVE: Bound = Bound::Above { limit: 5.0, fresh_for: Duration::from_secs(30) };
const BELOW: Bound = Bound::Below { limit: 5.0, fresh_for: Duration::from_secs(30) };

fn latest_checks(through: Timestamp, failed: impl IntoIterator<Item = Option<bool>>) -> Vec<CheckResult> {
    let times = (1..).map(|back: i64| through - SignedDuration::from_mins(back));
    let check = |(started, outcome): (Timestamp, Option<bool>)| Some(CheckResult { started, elapsed: Duration::ZERO, failure: outcome?.then(|| "503".to_owned()), certificate_expires: None });
    times.zip(failed).filter_map(check).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::held(ABOVE, 60, &[(10, 9.0), (40, 6.0), (90, 7.0)], Some(10), Some(true))]
#[case::held_to_the_second(ABOVE, 60, &[(30, 9.0), (90, 7.0)], Some(30), Some(true))]
#[case::a_second_short_between_its_samples(ABOVE, 60, &[(31, 9.0), (90, 7.0)], Some(31), None)]
#[case::began_after_a_sample_within_the_bound(ABOVE, 60, &[(10, 4.0), (60, 6.0), (90, 7.0)], Some(60), Some(false))]
#[case::may_have_begun_before_the_samples(ABOVE, 60, &[(60, 6.0), (90, 7.0)], Some(60), None)]
#[case::interrupted(ABOVE, 60, &[(10, 9.0), (40, 5.0), (90, 7.0)], Some(90), Some(false))]
#[case::clear(ABOVE, 60, &[(10, 9.0), (90, 5.0)], None, Some(false))]
#[case::below(BELOW, 60, &[(10, 4.0), (90, 1.0)], Some(10), Some(true))]
#[case::latest_as_old_as_it_may_be(ABOVE, 60, &[(10, 9.0), (70, 9.0)], Some(10), Some(true))]
#[case::latest_a_second_too_old(ABOVE, 59, &[(10, 9.0), (69, 9.0)], Some(10), None)]
#[case::fresh_breach_that_need_not_last(ABOVE, 0, &[(99, 9.0)], Some(99), Some(true))]
#[case::fresh_sample_within_the_bound(ABOVE, 0, &[(99, 1.0)], None, Some(false))]
#[case::old_breach_that_need_not_last(ABOVE, 0, &[(40, 9.0)], Some(40), None)]
#[case::old_sample_within_the_bound(ABOVE, 0, &[(40, 1.0)], None, None)]
#[case::old_sample_that_the_caller_calls_fresh(Bound::Above { limit: 5.0, fresh_for: MINUTE }, 0, &[(40, 9.0)], Some(40), Some(true))]
#[case::not_a_number_after_a_breach(ABOVE, 60, &[(10, 9.0), (80, 9.0), (90, f64::NAN)], Some(10), Some(true))]
#[case::not_a_number_alone(ABOVE, 0, &[(90, f64::NAN)], None, None)]
#[case::unknown(ABOVE, 0, &[], None, None)]
#[case::later_samples_alone(BELOW, 0, &[(101, 1.0)], None, None)]
#[case::silent(Bound::Absent, 60, &[(40, 9.0)], Some(40), Some(true))]
#[case::silent_for_less(Bound::Absent, 60, &[(41, 9.0)], Some(41), Some(false))]
#[case::silent_but_for_no_number(Bound::Absent, 60, &[(40, 9.0), (90, f64::NAN)], Some(40), Some(true))]
#[case::never_seen(Bound::Absent, 60, &[], None, Some(true))]
fn a_threshold_is_decided_by_fresh_samples_that_cover_the_time_it_has_to_hold(
    #[case] bound: Bound,
    #[case] held: u64,
    #[case] samples: &[(i64, f64)],
    #[case] since: Option<i64>,
    #[case] firing: Option<bool>,
) -> Result<(), Box<dyn Error>> {
    let rule = ThresholdRule { name: "depth".to_owned(), bound, held: Duration::from_secs(held) };
    let samples = samples.iter().rev().map(|&(at, value)| Ok((Timestamp::from_second(at)?, value))).collect::<Result<Vec<_>, jiff::Error>>()?;
    let alert = rule.evaluate(BTreeMap::new(), samples, Timestamp::from_second(100)?);
    assert_eq!((alert.evidence.since.map(Timestamp::as_second), alert.firing), (since, firing));
    Ok(())
}

#[rstest]
#[case::at_its_share(4, Some(false))]
#[case::past_its_share(5, Some(true))]
fn a_burn_rate_fires_once_failures_exceed_their_share(#[case] failures: usize, #[case] firing: Option<bool>) -> Result<(), Box<dyn Error>> {
    let rule = "page=0.02:10m:10m".parse()?;
    let objective = ServiceLevelObjective::new("0.9".parse()?, 2_000 * MINUTE, MINUTE, [rule])?;
    let through = Timestamp::from_second(600_000)?;
    let report = objective.evaluate(PROBE, latest_checks(through, (0..10).map(|back| Some(back < failures))), through);
    assert_eq!(report.alerts().map(|alert| alert.firing).collect::<Vec<_>>(), [firing], "2% of a budget of 200 failures is 4");
    Ok(())
}

#[property_test]
fn a_burn_rate_is_decided_once_no_missing_check_can_change_it(
    #[strategy = select(vec![500, 900, 990, 999])] target: u64,
    #[strategy = select(vec![20, 50, 100, 500])] budget: u64,
    #[strategy = (1..=20_u32).prop_flat_map(|long| (1..=long, Just(long)))] windows: (u32, u32),
    #[strategy = prop_oneof![1..4_u32, 1..100_u32]] multiple: u32,
    #[strategy = vec(prop_oneof![4 => Just(Some(true)), 3 => Just(Some(false)), 1 => Just(None)], 20)] checks: Vec<Option<bool>>,
) {
    let (short, long) = windows;
    let share = budget * (1_000 - target) * u64::from(long * multiple);
    prop_assume!(share < u64::from(long) * 1_000_000, "the rule could never fire");
    let rule = BurnRateRule { name: "page".to_owned(), budget: Decimal::new(budget.cast_signed(), 3), short: MINUTE * short, long: MINUTE * long };
    let objective = ServiceLevelObjective::new(Decimal::new(target.cast_signed(), 3), MINUTE * (long * multiple), MINUTE, [rule]).map_err(|refused| TestCaseError::fail(refused.to_string()))?;
    let through = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(600_000);
    let report = objective.evaluate(PROBE, latest_checks(through, checks.iter().copied()), through);

    let fires = |missing: bool| {
        let failed = |window: u32| checks.iter().take(window as usize).filter(|failed| failed.unwrap_or(missing)).count() as u64;
        [short, long].into_iter().all(|window| failed(window) * u64::from(long) * 1_000_000 > share * u64::from(window))
    };
    prop_assert_eq!(report.alerts().map(|alert| alert.firing).collect::<Vec<_>>(), [(fires(false) == fires(true)).then(|| fires(true))]);
}
