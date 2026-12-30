use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::{prop_assert, prop_assert_eq, prop_assume, prop_oneof, property_test};
use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::alerts::{AlertState, Rule, Severity};
use zirbana_monitoring::comparison::{Outcomes, Traffic};
use zirbana_monitoring::objectives::{Availability, BurnRate, Outage};
use zirbana_monitoring::probes::{CheckResult, FailureKind, RequestFailure, TransportFailure};

use crate::{Failure, PROBE, at, decided};

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);
const TIMEOUT: FailureKind = FailureKind::Transport(TransportFailure::Timeout);
const UNAVAILABLE: FailureKind = FailureKind::Status(StatusCode::SERVICE_UNAVAILABLE);

fn checks_before(through: Timestamp, failed: impl IntoIterator<Item = Option<bool>>) -> Vec<CheckResult> {
    let starts = (1..).map(|minutes| through - SignedDuration::from_mins(minutes));
    starts.zip(failed).filter_map(|(started, failed)| Some(CheckResult::probe(started, failed?.then_some(UNAVAILABLE)))).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_objective_is_decided_once_no_missing_check_can_change_it(
    #[strategy = (1..30_i64, 0..60_u64)] window: (i64, u64),
    #[strategy = prop_oneof![Just(500), Just(750), Just(900), Just(999), 1..1_000_i64]] target: i64,
    #[strategy = vec((-3..33_i64, 0..60_i64, prop_oneof![3 => Just(None), 1 => Just(Some(UNAVAILABLE)), 1 => Just(Some(TIMEOUT))]), 0..60)] checks: Vec<(i64, i64, Option<FailureKind>)>,
) {
    let (slots, spare) = window;
    let at = |slot: i64, second: i64| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(720_000 + 60 * slot + second);
    let objective = ServiceLevelObjective::new("pages".to_owned(), Decimal::new(target, 3), Duration::from_secs(60 * slots.cast_unsigned() + spare), Duration::from_mins(1), [])?;
    let report = objective.evaluate(PROBE, checks.iter().map(|&(slot, second, failure)| CheckResult::probe(at(slot, second), failure)), at(slots, 30));

    let outcomes = (0..slots).filter_map(|slot| {
        let (is_up, second) = checks.iter().filter(|(checked, ..)| *checked == slot).map(|(_, second, failure)| (failure.is_none(), *second)).min()?;
        Some((slot, at(slot, second), is_up))
    });
    let outcomes = outcomes.collect::<Vec<_>>();
    let counted = |from: i64, until: i64| {
        let [failed, available] = [false, true].map(|state| outcomes.iter().map(|(slot, _, is_up)| i64::from((from..until).contains(slot) && *is_up == state)).sum::<i64>());
        [available, failed, until - from - available - failed]
    };
    let measured = |Availability { available, failed, unobserved }| [available, failed, unobserved].map(u64::cast_signed);
    let [available, _, missing] = counted(0, slots);
    prop_assert_eq!(measured(report.measured), counted(0, slots));
    let is_missed = |passed: i64| (available + passed) * 1_000 < target * slots;
    prop_assert_eq!(report.state, decided(|failed| is_missed(if failed { 0 } else { missing })), "over every way the missing checks could have ended");

    let outages = iter::once(true).chain(outcomes.iter().map(|(.., is_up)| *is_up)).zip(&outcomes).filter(|(was_up, (.., is_up))| *was_up && !is_up).map(|(_, (slot, began, _))| {
        let recovery = outcomes.iter().find(|(later, _, is_up)| later > slot && *is_up);
        (*began, recovery.map(|(_, recovered, _)| *recovered), counted(*slot, recovery.map_or(slots, |(later, ..)| *later)))
    });
    prop_assert!(report.outages.iter().all(|outage| !outage.causes.is_empty()));
    prop_assert_eq!(report.outages.iter().map(|outage| (outage.began, outage.recovered, measured(outage.measured))).collect::<Vec<_>>(), outages.collect::<Vec<_>>());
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
    let condition = BurnRate { budget: Decimal::new(budget.cast_signed(), 3), short: MINUTE * short, long: MINUTE * long };
    let rule = Rule { name: "page".to_owned(), severity: Severity::Error, condition };
    let objective = ServiceLevelObjective::new("pages".to_owned(), Decimal::new(target.cast_signed(), 3), MINUTE * (long * multiple), MINUTE, [rule])?;
    let through = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(600_000);
    let report = objective.evaluate(PROBE, checks_before(through, checks.iter().copied()), through);

    let fires = |missing: bool| {
        let failed = |window: u32| checks.iter().take(window as usize).filter(|failed| failed.unwrap_or(missing)).count() as u64;
        [short, long].into_iter().all(|window| failed(window) * u64::from(long) * 1_000_000 > share * u64::from(window))
    };
    prop_assert_eq!(report.alerts.iter().map(|alert| alert.state).collect::<Vec<_>>(), [decided(fires)]);
}

// --- [REQUESTS]

#[rstest]
#[case::a_quiet_interval_counts_neither_way([Some((990, 10)), Some((0, 0)), Some((990, 10)), Some((990, 10))], [2_970, 30, 0], AlertState::Clear)]
#[case::one_failure_beyond_the_budget([Some((990, 10)), Some((0, 0)), Some((990, 10)), Some((989, 11))], [2_969, 31, 0], AlertState::Firing)]
#[case::an_unread_interval_may_have_failed_as_a_whole([Some((990, 10)), None, Some((990, 10)), Some((990, 10))], [2_970, 30, 1_000], AlertState::Undetermined)]
#[case::nobody_asked([Some((0, 0)); 4], [0, 0, 0], AlertState::Clear)]
#[case::nobody_asked_as_far_as_anybody_read([Some((0, 0)), None, None, None], [0, 0, 3], AlertState::Undetermined)]
fn an_interval_weighs_as_much_as_its_requests(#[case] minutes: [Option<(u64, u64)>; 4], #[case] counted: [u64; 3], #[case] state: AlertState) -> Result<(), Failure> {
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.99".parse()?, 4 * MINUTE, MINUTE, ["page=1:1m:2m".parse()?])?;
    let results = (0..).zip(minutes).filter_map(|(minute, counts)| {
        let (succeeded, failed) = counts?;
        CheckResult::requests(at(60 * minute), &Traffic { outcomes: Some(Outcomes { succeeded, failed }), ..Traffic::default() }, None)
    });
    let report = objective.evaluate(PROBE, results, at(240));
    let Availability { available, failed, unobserved } = report.measured;
    assert_eq!(([available, failed, unobserved], report.state), (counted, state));
    Ok(())
}

#[test]
fn an_outage_lasts_until_requests_are_answered_in_time_again() -> Result<(), Failure> {
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.95".parse()?, 4 * MINUTE, MINUTE, [])?;
    let served = |fast: u64, slow: u64| Traffic {
        outcomes: Some(Outcomes { succeeded: fast + slow, failed: 0 }),
        latencies: BTreeMap::from([(Duration::from_millis(250), fast), (Duration::from_millis(500), slow)]),
    };
    let traffic = [served(990, 10), served(900, 100), served(0, 0), served(960, 40)];
    let results = (0..).zip(&traffic).filter_map(|(minute, traffic)| CheckResult::requests(at(60 * minute), traffic, Some(Duration::from_millis(300))));
    let report = objective.evaluate(PROBE, results, at(240));
    let late = BTreeSet::from([FailureKind::Request(RequestFailure::Late)]);
    assert_eq!(report.outages, [Outage { began: at(60), recovered: Some(at(180)), measured: Availability { available: 900, failed: 100, unobserved: 0 }, causes: late }]);
    assert_eq!(CheckResult::requests(at(0), &Traffic { outcomes: None, ..served(1, 0) }, None), None, "nobody knows which failed");
    Ok(())
}
