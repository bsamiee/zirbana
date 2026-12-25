use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::{btree_map, btree_set};
use proptest::prelude::{Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::select;
use zirbana_docker::devices::{Accelerators, DeviceError, Holder};

// --- [FIXTURES] ------------------------------------------------------------------------

const WORKLOADS: [&str; 3] = ["maps", "search", "vision"];

fn holders() -> impl Strategy<Value = Holder> {
    prop_oneof![select(&WORKLOADS).prop_map(|name| Holder::Workload(name.to_owned())), select(&WORKLOADS).prop_map(|name| Holder::Container(name.to_owned())), (1_u32..3).prop_map(Holder::Process),]
}

fn accelerators() -> impl Strategy<Value = Accelerators> {
    btree_map((0_u8..8).prop_map(|index| format!("nvidia.com/gpu={index}")), btree_set(holders(), 0..3), 0..8).prop_map(|devices| Accelerators { devices })
}

fn requests() -> impl Strategy<Value = BTreeMap<String, NonZero<u16>>> {
    btree_map(select(&WORKLOADS).prop_map(str::to_owned), (0_u16..4).prop_map(|more| NonZero::<u16>::MIN.saturating_add(more)), 1..4)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_gpu_goes_to_one_workload_and_stays_with_the_one_that_holds_it(#[strategy = accelerators()] held: Accelerators, #[strategy = requests()] requests: BTreeMap<String, NonZero<u16>>) {
    let wanted = requests.values().map(|count| u32::from(count.get())).sum::<u32>();
    let claims = match held.claim(&requests) {
        Err(DeviceError::Capacity { .. }) => {
            prop_assert!(held.available(&requests) < wanted, "{} of {} are available", wanted, held.available(&requests));
            return Ok(());
        }
        claimed => claimed?,
    };
    prop_assert!(held.available(&requests) >= wanted);
    let given = claims.iter().flat_map(|(workload, claim)| claim.device_ids.iter().flatten().map(move |device| (device, workload))).collect::<Vec<_>>();
    prop_assert_eq!(given.iter().map(|(device, _)| device).collect::<BTreeSet<_>>().len(), given.len(), "no device is given twice");
    for (workload, count) in &requests {
        let own = BTreeSet::from([Holder::Workload(workload.clone())]);
        let (kept, taken): (Vec<_>, Vec<_>) = given.iter().filter(|(_, to)| *to == workload).partition(|(device, _)| held.devices.get(*device) == Some(&own));
        let holds = held.devices.values().filter(|holders| **holders == own).count();
        prop_assert_eq!((kept.len() + taken.len(), kept.len()), (usize::from(count.get()), holds.min(count.get().into())), "{} keeps what it holds", workload);
        prop_assert!(taken.iter().all(|(device, _)| held.devices.get(*device).is_some_and(BTreeSet::is_empty)), "{} takes free devices alone", workload);
    }
}
