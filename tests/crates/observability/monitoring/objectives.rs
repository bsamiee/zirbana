use core::iter;
use core::time::Duration;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "shop", environment: "production", name: "cart", location: "external" };

fn checked(at: Timestamp, failure: Option<&str>) -> CheckResult { CheckResult { started: at, elapsed: Duration::ZERO, failure: failure.map(str::to_owned), certificate_expires: None } }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_objective_is_decided_once_no_missing_check_can_change_it(
    #[strategy = (1..30_i64, 0..60_u64)] window: (i64, u64),
    #[strategy = prop_oneof![Just(500), Just(750), Just(900), Just(999), 1..1_000_i64]] target: i64,
    #[strategy = vec((-3..33_i64, 0..60_i64, prop_oneof![3 => Just(None), 1 => Just(Some("503")), 1 => Just(Some("timeout"))]), 0..60)] checks: Vec<(i64, i64, Option<&'static str>)>,
) {
    let (slots, spare) = window;
    let at = |slot: i64, second: i64| Timestamp::UNIX_EPOCH + SignedDuration::from_secs(720_000 + 60 * slot + second);
    let objective = ServiceLevelObjective::new("pages".to_owned(), Decimal::new(target, 3), Duration::from_secs(60 * slots.cast_unsigned() + spare), Duration::from_mins(1), [])?;
    let report = objective.evaluate(PROBE, checks.iter().map(|&(slot, second, failure)| checked(at(slot, second), failure)), at(slots, 30));

    let decided = (0..slots).filter_map(|slot| {
        let (is_up, second) = checks.iter().filter(|(stated, ..)| *stated == slot).map(|(_, second, failure)| (failure.is_none(), *second)).min()?;
        Some((slot, at(slot, second), is_up))
    });
    let decided = decided.collect::<Vec<_>>();
    let counted = |from: i64, until: i64| {
        let [failed, available] = [false, true].map(|state| decided.iter().map(|(slot, _, is_up)| i64::from((from..until).contains(slot) && *is_up == state)).sum::<i64>());
        [available, failed, until - from - available - failed]
    };
    let measured = |Availability { available, failed, unobserved }| [available, failed, unobserved].map(i64::from);
    let [available, _, missing] = counted(0, slots);
    prop_assert_eq!(measured(report.measured), counted(0, slots));
    let verdicts = (0..=missing).map(|passed| (available + passed) * 1_000 >= target * slots).dedup();
    prop_assert_eq!(report.met, verdicts.exactly_one().ok(), "over every way the missing checks could have ended");

    let outages = iter::once(true).chain(decided.iter().map(|(.., is_up)| *is_up)).zip(&decided).filter(|(was_up, (.., is_up))| *was_up && !is_up).map(|(_, (slot, began, _))| {
        let recovery = decided.iter().find(|(later, _, is_up)| later > slot && *is_up);
        (*began, recovery.map(|(_, recovered, _)| *recovered), counted(*slot, recovery.map_or(slots, |(later, ..)| *later)))
    });
    prop_assert!(report.outages.iter().all(|outage| !outage.causes.is_empty()));
    prop_assert_eq!(report.outages.iter().map(|outage| (outage.began, outage.recovered, measured(outage.measured))).collect::<Vec<_>>(), outages.collect::<Vec<_>>());
}
