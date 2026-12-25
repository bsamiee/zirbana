use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::select;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::alerts::{Bound, BurnRateRule, ThresholdRule};
use zirbana_monitoring::probes::CheckResult;

use crate::Failure;
use crate::objectives::PROBE;

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);

fn latest_checks(through: Timestamp, failed: impl IntoIterator<Item = Option<bool>>) -> Vec<CheckResult> {
    let times = (1..).map(|back: i64| through - SignedDuration::from_mins(back));
    let check = |(started, outcome): (Timestamp, Option<bool>)| Some(CheckResult { started, elapsed: Duration::ZERO, failure: outcome?.then(|| "503".to_owned()), certificate_expires: None });
    times.zip(failed).filter_map(check).collect()
}

fn bounds(fresh: u64) -> impl Strategy<Value = Bound> {
    let (limit, fresh_for) = (5.0, Duration::from_secs(fresh));
    select(vec![Bound::Above { limit, fresh_for }, Bound::Below { limit, fresh_for }, Bound::Absent])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_threshold_is_decided_once_nothing_before_its_samples_can_change_it(
    #[strategy = (0..=6_u64).prop_flat_map(bounds)] bound: Bound,
    #[strategy = 0..=6_u64] held: u64,
    #[strategy = btree_map(0..=12_i64, select(vec![1.0, 1.0, 5.0, 9.0, 9.0, f64::NAN]), 0..7)] samples: BTreeMap<i64, f64>,
) {
    let (now, at) = (10, |second: i64| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second));
    let rule = ThresholdRule { name: "depth".to_owned(), bound, held: Duration::from_secs(held) };
    let alert = rule.evaluate(BTreeMap::new(), samples.iter().rev().map(|(&second, &value)| (at(second), value)), at(now));

    let known = samples.into_iter().filter(|(second, value)| *second <= now && !value.is_nan()).collect::<BTreeMap<_, _>>();
    let latest = known.last_key_value().map(|(&second, _)| second);
    let breaches = |second: i64, before: bool| match (known.range(..=second).next_back(), bound) {
        (Some((_, value)), Bound::Above { limit, .. }) => *value > limit,
        (Some((_, value)), Bound::Below { limit, .. }) => *value < limit,
        (Some(_), Bound::Absent) | (None, _) => before,
    };
    let fires = |last: i64, before: bool| (0..=held).all(|back| breaches(last.saturating_sub_unsigned(back), before));
    let expected = match bound {
        Bound::Absent => (latest, Some(latest.is_none_or(|last| now.abs_diff(last) >= held))),
        Bound::Above { fresh_for, .. } | Bound::Below { fresh_for, .. } => {
            let fresh = latest.filter(|last| now.abs_diff(*last) <= fresh_for.as_secs());
            let since = latest.and_then(|last| (0..=last).rev().take_while(|second| breaches(*second, false)).last());
            (since, fresh.filter(|last| fires(*last, false) == fires(*last, true)).map(|last| fires(last, true)))
        }
    };
    prop_assert_eq!((alert.evidence.since.map(Timestamp::as_second), alert.firing), expected);
}

#[test]
fn a_burn_rate_fires_once_failures_exceed_their_share() -> Result<(), Failure> {
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.9".parse()?, 2_000 * MINUTE, MINUTE, ["page=0.02:10m:10m".parse()?])?;
    let through = Timestamp::from_second(600_000)?;
    let firing = |failures| objective.evaluate(PROBE, latest_checks(through, (0..10).map(|back| Some(back < failures))), through).alerts().map(|alert| alert.firing).collect::<Vec<_>>();
    assert_eq!([4, 5].map(firing), [[Some(false)], [Some(true)]], "2% of a budget of 200 failures is 4");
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
    let objective = ServiceLevelObjective::new("pages".to_owned(), Decimal::new(target.cast_signed(), 3), MINUTE * (long * multiple), MINUTE, [rule]).map_err(|refused| TestCaseError::fail(refused.to_string()))?;
    let through = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(600_000);
    let report = objective.evaluate(PROBE, latest_checks(through, checks.iter().copied()), through);

    let fires = |missing: bool| {
        let failed = |window: u32| checks.iter().take(window as usize).filter(|failed| failed.unwrap_or(missing)).count() as u64;
        [short, long].into_iter().all(|window| failed(window) * u64::from(long) * 1_000_000 > share * u64::from(window))
    };
    prop_assert_eq!(report.alerts().map(|alert| alert.firing).collect::<Vec<_>>(), [(fires(false) == fires(true)).then(|| fires(true))]);
}
