use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::{Just, Strategy};
use proptest::{prop_assert_eq, prop_assume, prop_oneof, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::alerts::{Bound, CaptureSchedule, ThresholdRule};
use zirbana_monitoring::{objectives::BurnRateRule, probes::CheckResult};

use crate::{Failure, PROBE};

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);

fn checks_before(through: Timestamp, failed: impl IntoIterator<Item = Option<bool>>) -> Vec<CheckResult> {
    (1..)
        .map(|minutes| through - SignedDuration::from_mins(minutes))
        .zip(failed)
        .filter_map(|(started, outcome)| Some(CheckResult { started, elapsed: Duration::ZERO, failure: outcome?.then(|| "503".to_owned()), certificate_expires: None }))
        .collect()
}

fn bounds(fresh: u64) -> impl Strategy<Value = Bound> {
    let (limit, fresh_for) = (5.0, Duration::from_secs(fresh));
    select(vec![Bound::Above { limit, fresh_for }, Bound::Below { limit, fresh_for }, Bound::Absent])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_fresh_capture_preserves_a_skipped_run_across_an_incomplete_listing() -> Result<(), Failure> {
    let at = |second| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second);
    let schedule = CaptureSchedule { anchor: at(17), every: MINUTE, within: MINUTE, keep: 2 * MINUTE };
    let first = schedule.review(None, at(40), [(at(18), at(31))], true)?;
    let runs = [(at(137), at(138)), (at(18), at(31))];
    let unread = schedule.review(Some(first), at(140), runs, false)?;
    let gap = schedule.review(Some(unread), at(141), runs, true)?;
    let recovered = schedule.review(Some(gap), at(142), runs, true)?;
    let later = schedule.review(Some(recovered), at(203), [(at(197), at(202)), runs[0]], true)?;
    assert_eq!((unread.firing, gap.firing, gap.missed, recovered.firing, recovered.missed, later.firing), (None, Some(true), Some(at(77)), Some(false), Some(at(77)), Some(false)));
    Ok(())
}

#[test]
fn only_a_due_run_inside_retention_can_be_missed() -> Result<(), Failure> {
    let at = |second| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second);
    let schedule = CaptureSchedule { anchor: at(0), every: MINUTE, within: Duration::from_secs(20), keep: MINUTE };
    let first = schedule.review(None, at(5), [(at(0), at(5))], true)?;
    let recent = [(at(120), at(125))];
    let pruned = schedule.review(Some(first), at(199), recent, true)?;
    let late = schedule.review(Some(pruned), at(200), recent, true)?;
    let changed = CaptureSchedule { every: 2 * MINUTE, ..schedule }.review(Some(pruned), at(200), recent, true)?;
    assert_eq!((pruned.firing, late.missed, changed.missed), (Some(false), Some(at(180)), None));
    Ok(())
}

#[property_test]
fn a_threshold_is_decided_once_nothing_before_its_samples_can_change_it(
    #[strategy = (0..=6_u64).prop_flat_map(bounds)] bound: Bound,
    #[strategy = 0..=6_u64] held: u64,
    #[strategy = btree_map(0..=12_i64, select(vec![1.0, 1.0, 5.0, 9.0, 9.0, f64::NAN]), 0..7)] samples: BTreeMap<i64, f64>,
) {
    let (now, at) = (10, |second: i64| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second));
    let rule = ThresholdRule { name: "depth".to_owned(), bound, held: Duration::from_secs(held) };
    let alert = rule.evaluate(BTreeMap::new(), samples.iter().rev().map(|(&second, &value)| (at(second), value)), at(now));

    let mut known = samples.into_iter().filter(|(second, value)| *second <= now && !value.is_nan()).collect::<BTreeMap<_, _>>();
    let latest = known.last_key_value().map(|(&second, _)| second);
    if let Bound::Above { fresh_for, .. } | Bound::Below { fresh_for, .. } = bound {
        let gap = (0..=now)
            .rev()
            .find(|second| known.range(..=*second).next_back().zip(known.range(*second + 1..).next()).is_some_and(|((&before, _), (&after, _))| after.abs_diff(before) > fresh_for.as_secs()));
        known.retain(|second, _| gap.is_none_or(|gap| *second > gap));
    }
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

#[rstest]
#[case::above("queue=above:1000:10m:3m", Bound::Above { limit: 1000.0, fresh_for: 3 * MINUTE }, 10 * MINUTE)]
#[case::below("disk=below:-0.5:0s:1h 30m", Bound::Below { limit: -0.5, fresh_for: 90 * MINUTE }, Duration::ZERO)]
#[case::absent("silent=absent:6h", Bound::Absent, 360 * MINUTE)]
fn a_threshold_reads_as_it_is_shown(#[case] text: &str, #[case] bound: Bound, #[case] held: Duration) -> Result<(), Failure> {
    let rule = text.parse::<ThresholdRule>()?;
    assert_eq!((rule.to_string().as_str(), text.split_once('=').map(|(name, _)| name), rule.bound, rule.held), (text, Some(&*rule.name), bound, held));
    Ok(())
}

#[rstest]
#[case::nameless("=absent:6h")]
#[case::unknown_bound("queue=near:1000:10m:3m")]
#[case::limit_without_an_order("queue=above:NaN:10m:3m")]
#[case::above_without_freshness("queue=above:1000:10m")]
#[case::absent_without_a_time("silent=absent")]
#[case::absent_with_a_limit("silent=absent:1000:6h:3m")]
#[case::number_where_a_time_is_due("silent=absent:6")]
fn a_threshold_outside_its_grammar_is_refused(#[case] text: &str) {
    assert_eq!(text.parse::<ThresholdRule>().map_err(|refused| refused.setting), Err("alert"), "`{text}`");
}

#[test]
fn a_burn_rate_fires_once_failures_exceed_their_share() -> Result<(), Failure> {
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.9".parse()?, 2_000 * MINUTE, MINUTE, ["page=0.02:10m:10m".parse()?])?;
    let through = Timestamp::from_second(600_000)?;
    let firing = |failures| objective.evaluate(PROBE, checks_before(through, (0..10).map(|back| Some(back < failures))), through).alerts().map(|alert| alert.firing).collect::<Vec<_>>();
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
    let objective = ServiceLevelObjective::new("pages".to_owned(), Decimal::new(target.cast_signed(), 3), MINUTE * (long * multiple), MINUTE, [rule])?;
    let through = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(600_000);
    let report = objective.evaluate(PROBE, checks_before(through, checks.iter().copied()), through);

    let fires = |missing: bool| {
        let failed = |window: u32| checks.iter().take(window as usize).filter(|failed| failed.unwrap_or(missing)).count() as u64;
        [short, long].into_iter().all(|window| failed(window) * u64::from(long) * 1_000_000 > share * u64::from(window))
    };
    prop_assert_eq!(report.alerts().map(|alert| alert.firing).collect::<Vec<_>>(), [(fires(false) == fires(true)).then(|| fires(true))]);
}
