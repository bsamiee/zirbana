use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use proptest::collection::btree_map;
use proptest::sample::select;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::{Rule, Severity};
use zirbana_monitoring::thresholds::{Limit, Side, Threshold};

use crate::{Failure, decided};

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);
const LIMIT: f64 = 5.0;

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_threshold_is_decided_once_nothing_before_its_samples_can_change_it(
    #[strategy = select(vec![Some(Side::Above), Some(Side::Below), None])] side: Option<Side>,
    #[strategy = 0..=6_u64] held: u64,
    #[strategy = 0..=6_u64] fresh_for: u64,
    #[strategy = btree_map(0..=12_i64, select(vec![1.0, 1.0, 5.0, 9.0, 9.0, f64::NAN]), 0..7)] samples: BTreeMap<i64, f64>,
) {
    let (now, at) = (10, |second: i64| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second));
    let limit = side.map(|side| Limit::new(side, LIMIT, Duration::from_secs(held), Duration::from_secs(fresh_for))).transpose()?;
    let condition = limit.map_or(Threshold::Absent { held: Duration::from_secs(held) }, Threshold::Limit);
    let rule = Rule { name: "depth".to_owned(), severity: Severity::Error, condition };
    let alert = rule.evaluate(BTreeMap::new(), samples.iter().rev().map(|(&second, &value)| (at(second), value)), at(now));

    let mut known = samples.into_iter().filter(|(second, value)| *second <= now && !value.is_nan()).collect::<BTreeMap<_, _>>();
    let latest = known.last_key_value().map(|(&second, _)| second);
    let expected = match side {
        None => (latest, decided(|_| latest.is_none_or(|last| now.abs_diff(last) >= held))),
        Some(side) => {
            let gap =
                (0..=now).rev().find(|second| known.range(..=*second).next_back().zip(known.range(*second + 1..).next()).is_some_and(|((&before, _), (&after, _))| after.abs_diff(before) > fresh_for));
            known.retain(|second, _| gap.is_none_or(|gap| *second > gap));
            let breaches = |second: i64, before: bool| match (known.range(..=second).next_back(), side) {
                (Some((_, value)), Side::Above) => *value > LIMIT,
                (Some((_, value)), Side::Below) => *value < LIMIT,
                (None, _) => before,
            };
            let fresh = latest.filter(|last| now.abs_diff(*last) <= fresh_for);
            let since = latest.and_then(|last| (0..=last).rev().take_while(|second| breaches(*second, false)).last());
            (since, decided(|before| fresh.map_or(before, |last| (0..=held).all(|back| breaches(last.saturating_sub_unsigned(back), before)))))
        }
    };
    prop_assert_eq!((alert.evidence.since.map(Timestamp::as_second), alert.state), expected);
}

#[rstest]
#[case::above("queue=above:1000:10m:3m", Limit::new(Side::Above, 1000.0, 10 * MINUTE, 3 * MINUTE).map(Threshold::Limit))]
#[case::below("disk=below:-0.5:0s:1h 30m", Limit::new(Side::Below, -0.5, Duration::ZERO, 90 * MINUTE).map(Threshold::Limit))]
#[case::absent("silent=absent:6h", Ok(Threshold::Absent { held: 360 * MINUTE }))]
fn a_threshold_reads_as_it_is_shown(#[case] text: &str, #[case] condition: Result<Threshold, InvalidSetting>) -> Result<(), Failure> {
    let rule = text.parse::<Rule<Threshold>>()?;
    assert_eq!((rule.to_string().as_str(), rule.condition, rule.severity), (text, condition?, Severity::Warning));
    Ok(())
}

#[rstest]
#[case::nameless("=absent:6h", "alert")]
#[case::spaced_name("late job=absent:6h", "alert")]
#[case::unknown_side("queue=near:1000:10m:3m", "alert")]
#[case::limit_without_an_order("queue=above:NaN:10m:3m", "limit")]
#[case::above_without_freshness("queue=above:1000:10m", "alert")]
#[case::absent_with_a_limit("silent=absent:1000:6h:3m", "alert")]
#[case::number_where_a_time_is_due("silent=absent:6", "alert")]
#[case::absence_that_always_fires("silent=absent:0s", "alert")]
#[case::sample_that_is_never_fresh("queue=above:1000:10m:0s", "alert")]
fn a_threshold_outside_its_grammar_is_refused(#[case] text: &str, #[case] setting: &str) {
    assert_eq!(text.parse::<Rule<Threshold>>().map_err(|refusal| refusal.setting), Err(setting), "`{text}`");
}
