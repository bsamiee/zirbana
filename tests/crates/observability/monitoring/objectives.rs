use core::{iter, time::Duration};

use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::{prop_assert, prop_assert_eq, prop_assume, prop_oneof, property_test};
use reqwest::StatusCode;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::alerts::{AlertState, Rule, Severity};
use zirbana_monitoring::objectives::{Availability, BurnRate};
use zirbana_monitoring::probes::{CheckResult, FailureKind, TransportFailure};

use crate::{Failure, PROBE, decided};

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);
const TIMEOUT: FailureKind = FailureKind::Transport(TransportFailure::Timeout);
const UNAVAILABLE: FailureKind = FailureKind::Status(StatusCode::SERVICE_UNAVAILABLE);

const fn check_result(at: Timestamp, failure: Option<FailureKind>) -> CheckResult { CheckResult { started: at, elapsed: Duration::ZERO, failure, certificate_expires: None } }

fn checks_before(through: Timestamp, failed: impl IntoIterator<Item = Option<bool>>) -> Vec<CheckResult> {
    let starts = (1..).map(|minutes| through - SignedDuration::from_mins(minutes));
    starts.zip(failed).filter_map(|(started, failed)| Some(check_result(started, failed?.then_some(UNAVAILABLE)))).collect()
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
    let report = objective.evaluate(PROBE, checks.iter().map(|&(slot, second, failure)| check_result(at(slot, second), failure)), at(slots, 30));

    let outcomes = (0..slots).filter_map(|slot| {
        let (is_up, second) = checks.iter().filter(|(checked, ..)| *checked == slot).map(|(_, second, failure)| (failure.is_none(), *second)).min()?;
        Some((slot, at(slot, second), is_up))
    });
    let outcomes = outcomes.collect::<Vec<_>>();
    let counted = |from: i64, until: i64| {
        let [failed, available] = [false, true].map(|state| outcomes.iter().map(|(slot, _, is_up)| i64::from((from..until).contains(slot) && *is_up == state)).sum::<i64>());
        [available, failed, until - from - available - failed]
    };
    let measured = |Availability { available, failed, unobserved }| [available, failed, unobserved].map(i64::from);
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

#[test]
fn a_burn_rate_fires_once_failures_exceed_their_share() -> Result<(), Failure> {
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.9".parse()?, 2_000 * MINUTE, MINUTE, ["page=0.02:10m:10m".parse()?])?;
    let through = Timestamp::from_second(600_000)?;
    let states = |failures| objective.evaluate(PROBE, checks_before(through, (0..10).map(|back| Some(back < failures))), through).alerts.into_iter().map(|alert| alert.state).collect::<Vec<_>>();
    assert_eq!([4, 5].map(states), [[AlertState::Clear], [AlertState::Firing]], "2% of a budget of 200 failures is 4");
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
