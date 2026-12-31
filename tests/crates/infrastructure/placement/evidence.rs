use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use zirbana::literal;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana_placement::inventory::{Compute, Evidence, Workload};

use crate::{Failure, on, web};

// --- [FIXTURES] ------------------------------------------------------------------------

fn copy(machine: &str, mebibytes: u64) -> Workload { Workload::copy(literal!(Id<Machine>, machine), Compute { memory: NonZero::new(mebibytes << 20).map(Size), .. }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn copies_of_one_reading_add_up_and_each_machine_keeps_their_largest_limits() {
    let evidence = [("box", 128), ("web", 512), ("web", 256)].map(|(machine, limit)| (web("shop"), copy(machine, limit))).into_iter().collect::<Evidence>();
    let limits = [("box", 128), ("web", 512)].map(|(machine, limit)| copy(machine, limit).compute).into_iter().flatten().collect();
    assert_eq!(evidence.workloads, BTreeMap::from([(web("shop"), Workload { running: Some(on(&[("box", 1), ("web", 2)])), compute: limits, .. })]));
}

#[rstest]
#[case::the_copy_that_is_gone_from_a_listed_machine("app:shop/process:web", &["web"], &[], &[])]
#[case::no_copy_on_a_machine_it_did_not_list("app:shop/process:web", &[], &[], &[("web", 1)])]
#[case::the_copy_that_moved("app:shop/process:web", &["box", "web"], &[("box", 1)], &[("box", 1)])]
#[case::the_copies_that_joined_the_one_it_knew("app:shop/process:web", &[], &[("web", 2)], &[("web", 2)])]
#[case::nothing_of_a_server_it_does_not_see("instance:main", &["web"], &[], &[("web", 1)])]
#[case::the_server_it_finds_elsewhere("instance:main", &["web"], &[("box", 1)], &[("box", 1)])]
fn a_later_reading_replaces(#[case] workload: &str, #[case] listed: &[&str], #[case] seen: &[(&str, usize)], #[case] want: &[(&str, usize)]) -> Result<(), Failure> {
    let workload = workload.parse::<Address>()?;
    let reading = |places: &[(&str, usize)]| -> Evidence { (!places.is_empty()).then(|| (workload.clone(), Workload { running: Some(on(places)), .. })).into_iter().collect() };
    let lists = |machine: &Id<{ Kind::Machine }>| listed.contains(&machine.name().as_ref());
    let running = reading(&[("web", 1)]).refreshed(reading(seen), lists).workloads.remove(&workload).and_then(|known| known.running);
    assert_eq!(running, Some(on(want)).filter(|on| !on.0.is_empty()));
    Ok(())
}
