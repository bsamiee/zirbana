use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use rust_decimal::Decimal;
use zirbana_monitoring::ServiceLevelObjective;
use zirbana_monitoring::objectives::{Availability, Outage};
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity};

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);
pub(crate) const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "shop", environment: "production", name: "cart", location: "external" };

fn checked(at: Timestamp, failure: Option<&str>) -> CheckResult { CheckResult { started: at, elapsed: Duration::ZERO, failure: failure.map(str::to_owned), certificate_expires: None } }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_objective_is_decided_once_no_missing_check_can_change_it(
    #[strategy = 1..30_u32] window: u32,
    #[strategy = prop_oneof![Just(500), Just(750), Just(900), Just(999), 1..1_000_u32]] target: u32,
    #[strategy = vec((-3..33_i64, 0..60_i64, prop_oneof![3 => Just(None), 1 => Just(Some("503")), 1 => Just(Some("timeout"))]), 0..60)] checks: Vec<(i64, i64, Option<&'static str>)>,
) {
    let origin = Timestamp::from_second(600_000).expect("a time");
    let at = |slot: i64, second: i64| origin + SignedDuration::from_secs(60 * slot + second);
    let objective = ServiceLevelObjective::new(Decimal::new(target.into(), 3), MINUTE * window, MINUTE, []).map_err(|refused| TestCaseError::fail(refused.to_string()))?;
    let report = objective.evaluate(PROBE, checks.iter().map(|&(slot, second, failure)| checked(at(slot, second), failure)), at(window.into(), 30));

    let mut slots = BTreeMap::<i64, (Vec<(Timestamp, &str)>, Vec<Timestamp>)>::new();
    for &(slot, second, failure) in checks.iter().filter(|(slot, ..)| (0..i64::from(window)).contains(slot)) {
        let (failed, passed) = slots.entry(slot).or_default();
        match failure {
            Some(kind) => failed.push((at(slot, second), kind)),
            None => passed.push(at(slot, second)),
        }
    }
    let failed = slots.values().filter(|(failed, _)| !failed.is_empty()).count() as u32;
    let available = slots.len() as u32 - failed;
    prop_assert_eq!(report.measured, Availability { expected: window, available, failed });
    let verdicts = (0..=window - available - failed).map(|passed| (available + passed) * 1_000 >= target * window).collect::<Vec<_>>();
    prop_assert_eq!(report.met, verdicts.iter().all(|met| *met == verdicts[0]).then_some(verdicts[0]), "over every way the missing checks could have ended");

    let mut outages = Vec::<Outage>::new();
    let mut open = false;
    for (slot, (failed, passed)) in &slots {
        match (failed.iter().min(), open) {
            (Some((began, _)), false) => {
                outages.push(Outage { began: *began, recovered: None, measured: Availability { expected: window - *slot as u32, available: 0, failed: 1 }, causes: [].into() });
                open = true;
            }
            (Some(_), true) => outages.iter_mut().rev().take(1).for_each(|outage| outage.measured.failed += 1),
            (None, true) => {
                let since = |outage: &Outage| ((outage.began.as_second() - origin.as_second()) / 60) as u32;
                outages.iter_mut().rev().take(1).for_each(|outage| (outage.recovered, outage.measured.expected) = (passed.iter().min().copied(), *slot as u32 - since(outage)));
                open = false;
            }
            (None, false) => (),
        }
    }
    prop_assert!(report.outages.iter().all(|outage| !outage.causes.is_empty()));
    let reported = report.outages.into_iter().map(|outage| Outage { causes: [].into(), ..outage }).collect::<Vec<_>>();
    prop_assert_eq!(reported, outages);
}
