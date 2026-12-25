use core::time::Duration;
use std::collections::BTreeMap;

use itertools::Itertools;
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
    #[strategy = vec((-3..33_i32, 0..60_i64, prop_oneof![3 => Just(None), 1 => Just(Some("503")), 1 => Just(Some("timeout"))]), 0..60)] checks: Vec<(i32, i64, Option<&'static str>)>,
) {
    let origin = Timestamp::UNIX_EPOCH + SignedDuration::from_hours(200);
    let at = |slot: i64, second: i64| origin + SignedDuration::from_secs(60 * slot + second);
    let objective = ServiceLevelObjective::new(Decimal::new(target.into(), 3), MINUTE * window, MINUTE, []).map_err(|refused| TestCaseError::fail(refused.to_string()))?;
    let report = objective.evaluate(PROBE, checks.iter().map(|&(slot, second, failure)| checked(at(slot.into(), second), failure)), at(window.into(), 30));

    let mut slots = BTreeMap::<u32, (Vec<Timestamp>, Vec<Timestamp>)>::new();
    for (slot, second, failure) in checks.iter().filter_map(|&(slot, second, failure)| Some((u32::try_from(slot).ok().filter(|slot| *slot < window)?, second, failure))) {
        let (down, up) = slots.entry(slot).or_default();
        if failure.is_some() { down } else { up }.push(at(slot.into(), second));
    }
    let failed = slots.values().map(|(down, _)| u32::from(!down.is_empty())).sum::<u32>();
    let available = slots.values().map(|(down, _)| u32::from(down.is_empty())).sum::<u32>();
    prop_assert_eq!(report.measured, Availability { expected: window, available, failed });
    let verdicts = (0..=window - available - failed).map(|passed| (available + passed) * 1_000 >= target * window).dedup().collect::<Vec<_>>();
    prop_assert_eq!(report.met, verdicts.into_iter().exactly_one().ok(), "over every way the missing checks could have ended");

    let mut outages = Vec::<(u32, Outage)>::new();
    for (&slot, (down, up)) in &slots {
        let open = outages.last_mut().filter(|(_, outage)| outage.recovered.is_none());
        match (down.iter().min(), open) {
            (Some(_), Some((_, outage))) => outage.measured.failed += 1,
            (Some(&began), None) => outages.push((slot, Outage { began, recovered: None, measured: Availability { expected: window - slot, available: 0, failed: 1 }, causes: [].into() })),
            (None, Some((first, outage))) => (outage.recovered, outage.measured.expected) = (up.iter().min().copied(), slot - *first),
            (None, None) => (),
        }
    }
    prop_assert!(report.outages.iter().all(|outage| !outage.causes.is_empty()));
    let reported = report.outages.into_iter().map(|outage| Outage { causes: [].into(), ..outage }).collect::<Vec<_>>();
    prop_assert_eq!(reported, outages.into_iter().map(|(_, outage)| outage).collect::<Vec<_>>());
}
