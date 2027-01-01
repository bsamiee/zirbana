use core::{assert_matches, iter, time::Duration};
use std::collections::BTreeSet;

use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::any;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::{prop_assert, prop_assert_eq, prop_assume, prop_oneof, property_test};
use reqwest::StatusCode;
use rstest::rstest;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::alerts::{AlertState, Rule, Severity};
use zirbana_monitoring::comparison::{Histogram, Outcomes, Traffic};
use zirbana_monitoring::objectives::{Availability, BurnRate, Outage};
use zirbana_monitoring::probes::{CheckResult, FailureKind, ProbeIdentity};
use zirbana_monitoring::storage::{RetentionSubject, StoreError};

use crate::{Failure, PROBE, Site, Transport, at, decided};

// --- [VALUES] --------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);
const UNAVAILABLE: FailureKind = FailureKind::Status(StatusCode::SERVICE_UNAVAILABLE);

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHECKS]

#[property_test]
fn an_objective_and_its_rule_are_decided_once_no_missing_check_can_change_them(
    #[strategy = (1..=30_i64).prop_flat_map(|slots| (Just(slots), 1..=slots)).prop_flat_map(|(slots, long)| (Just(slots), Just(long), 1..=long))] windows: (i64, i64, i64),
    #[strategy = 0..60_u64] spare: u64,
    #[strategy = prop_oneof![select(vec![500, 750, 900, 999]), 1..1_000_i64]] target: i64,
    #[strategy = select(vec![20, 50, 100, 500])] budget: i64,
    #[strategy = vec((-3..33_i64, 0..60_i64, select(vec![None, None, None, Some(UNAVAILABLE), Some(FailureKind::Timeout)]), any::<bool>()), 0..60)] checks: Vec<(i64, i64, Option<FailureKind>, bool)>,
) {
    let (slots, long, short) = windows;
    prop_assume!(budget * (1_000 - target) * slots < long * 1_000_000, "the rule could never fire");
    let (at, minutes) = (|slot: i64, second: i64| at(720_000 + 60 * slot + second), |count: i64| Duration::from_secs(60 * count.cast_unsigned()));
    let rule = Rule { name: "page".to_owned(), severity: Severity::Error, condition: BurnRate { budget: Decimal::new(budget, 3), short: minutes(short), long: minutes(long) } };
    let objective = ServiceLevelObjective::new("pages".to_owned(), Decimal::new(target, 3), minutes(slots) + Duration::from_secs(spare), MINUTE, [rule])?;
    let results = checks.iter().map(|&(slot, second, failure, is_imported)| CheckResult { is_imported, ..CheckResult::probe(at(slot, second), failure) });
    let report = objective.evaluate(PROBE, results, at(slots, 30));

    let outcomes = (0..slots).filter_map(|slot| {
        let (_, is_up, second) = checks.iter().filter(|(checked, ..)| *checked == slot).map(|(_, second, failure, is_imported)| (*is_imported, failure.is_none(), *second)).min()?;
        Some((slot, at(slot, second), is_up))
    });
    let outcomes = outcomes.collect::<Vec<_>>();
    let counted = |from: i64, until: i64| {
        let [failed, available] = [false, true].map(|state| outcomes.iter().map(|(slot, _, is_up)| i64::from((from..until).contains(slot) && *is_up == state)).sum::<i64>());
        [available, failed, until - from - available - failed]
    };
    let measured = |Availability { available, failed, unobserved }| [available, failed, unobserved].map(u64::cast_signed);
    let spends = |budget: i64, long: i64, short: i64| {
        decided(|missing| {
            [long, short].into_iter().all(|window| {
                let [_, failed, unobserved] = counted(slots - window, slots);
                (failed + if missing { unobserved } else { 0 }) * long * 1_000_000 > budget * (1_000 - target) * slots * window
            })
        })
    };
    prop_assert_eq!(measured(report.measured), counted(0, slots));
    prop_assert_eq!((report.state, report.alerts.iter().map(|alert| alert.state).collect::<Vec<_>>()), (spends(1_000, slots, slots), vec![spends(budget, long, short)]));

    let outages = iter::once(true).chain(outcomes.iter().map(|(.., is_up)| *is_up)).zip(&outcomes).filter(|(was_up, (.., is_up))| *was_up && !is_up).map(|(_, (slot, began, _))| {
        let recovery = outcomes.iter().find(|(later, _, is_up)| later > slot && *is_up);
        (*began, recovery.map(|(_, recovered, _)| *recovered), counted(*slot, recovery.map_or(slots, |(later, ..)| *later)))
    });
    prop_assert!(report.outages.iter().all(|outage| !outage.causes.is_empty()));
    prop_assert_eq!(report.outages.iter().map(|outage| (outage.began, outage.recovered, measured(outage.measured))).collect::<Vec<_>>(), outages.collect::<Vec<_>>());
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
        CheckResult::requests(at(60 * minute), &Traffic { outcomes: Outcomes { succeeded, failed, .. }, ..Traffic::default() }, None)
    });
    let report = objective.evaluate(PROBE, results, at(240));
    let Availability { available, failed, unobserved } = report.measured;
    assert_eq!(([available, failed, unobserved], report.state), (counted, state));
    Ok(())
}

#[test]
fn an_outage_lasts_until_requests_are_answered_in_time_again() -> Result<(), Failure> {
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.95".parse()?, 4 * MINUTE, MINUTE, [])?;
    let served =
        |fast: u64, slow: u64| Traffic { outcomes: Outcomes { succeeded: fast + slow, .. }, latencies: Histogram::from_iter([(Duration::from_millis(250), fast), (Duration::from_millis(500), slow)]) };
    let traffic = [served(990, 10), served(900, 100), served(0, 0), served(960, 40)];
    let results = (0..).zip(&traffic).filter_map(|(minute, traffic)| CheckResult::requests(at(60 * minute), traffic, Some(Duration::from_millis(300))));
    let report = objective.evaluate(PROBE, results, at(240));
    let late = BTreeSet::from([FailureKind::Late]);
    assert_eq!(report.outages, [Outage { began: at(60), recovered: Some(at(180)), measured: Availability { available: 900, failed: 100, unobserved: 0 }, causes: late }]);
    assert_eq!(CheckResult::requests(at(0), &Traffic { outcomes: Outcomes { unknown: 1, .. }, ..served(1, 0) }, None), None, "nobody knows which failed");
    Ok(())
}

// --- [STORED_CHECKS]

#[tokio::test]
async fn an_objective_over_stored_checks_reads_the_checks_of_its_probe_alone() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let store = site.monitor("only").store;
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { name, ..PROBE });
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some(UNAVAILABLE)), (cart, 540, None), (mail, 420, None), (cart, 600, Some(UNAVAILABLE))] {
        store.record_checks(probe, [CheckResult::probe(at(second), failure)]).await?;
    }
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.5".parse()?, 3 * MINUTE, MINUTE, [])?;
    let report = store.evaluate(cart, &objective, at(600)).await?;
    assert_eq!((report.measured, report.state), (Availability { available: 1, failed: 1, unobserved: 1 }, AlertState::Undetermined));

    store.retain([(RetentionSubject::Checks, 2 * MINUTE)], at(0)).await?;
    assert_matches!(store.evaluate(cart, &objective, at(600)).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, Timestamp::MAX).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
