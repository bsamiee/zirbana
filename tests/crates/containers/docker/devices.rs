use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::{btree_map, btree_set};
use proptest::prelude::{Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::{property_test, sample::select};
use zirbana_docker::devices::{Accelerators, DeviceError, Holder};

// --- [FIXTURES] ------------------------------------------------------------------------

fn names() -> impl Strategy<Value = String> { select(&["maps", "search", "vision"]).prop_map(str::to_owned) }

fn accelerators() -> impl Strategy<Value = Accelerators> {
    let holders = prop_oneof![names().prop_map(Holder::Workload), names().prop_map(Holder::Container)];
    btree_map((0_u8..8).prop_map(|index| format!("nvidia.com/gpu={index}")), btree_set(holders, 0..3), 0..8).prop_map(|devices| Accelerators { devices })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn gpu_claims_are_exclusive_and_preserve_existing_assignments(
    #[strategy = accelerators()] held: Accelerators,
    #[strategy = btree_map(names(), (1_u16..5).prop_filter_map("a count", NonZero::new), 1..4)] requests: BTreeMap<String, NonZero<u16>>,
) {
    let (available, wanted) = (held.available(&requests), requests.values().map(|count| u32::from(count.get())).sum::<u32>());
    let claims = match held.claim(&requests) {
        Err(DeviceError::Capacity { .. }) => {
            prop_assert!(available < wanted, "{} of {} are available", available, wanted);
            return Ok(());
        }
        claimed => claimed?,
    };
    prop_assert!(available >= wanted, "{} of {} are available", available, wanted);
    let mut assigned = BTreeSet::new();
    for (workload, requested) in &requests {
        let (count, own) = (usize::from(requested.get()), BTreeSet::from([Holder::Workload(workload.clone())]));
        let devices = claims.get(workload).and_then(|claim| claim.device_ids.as_deref()).unwrap_or_default();
        let kept = devices.iter().filter(|&device| held.devices.get(device) == Some(&own)).count();
        let owned = held.devices.values().filter(|holders| **holders == own).count();
        prop_assert_eq!((devices.len(), kept), (count, owned.min(count)), "{} retains its GPUs", workload);
        let is_available = |device: &String| held.devices.get(device).is_some_and(|holders| holders.is_empty() || *holders == own);
        prop_assert!(devices.iter().all(|device| is_available(device) && assigned.insert(device)), "GPU conflict for {}: {:?}", workload, devices);
    }
}
