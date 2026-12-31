use core::{cell::RefCell, num::NonZero};
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use proptest::prelude::{any, prop_assert, prop_assert_eq};
use proptest::{bool::weighted, collection::vec};
use proptest::{property_test, sample::Index};
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::Resource;
use zirbana_docker::projects::plan::{Applied, Change, Plan, Removal, Step};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_step_runs_once_after_all_it_needs_and_a_failure_withholds_its_dependents_alone(
    #[strategy = vec((vec(any::<Index>(), 0..4), weighted(0.25), 0_usize..4), 4..12)] drawn: Vec<(Vec<Index>, bool, usize)>,
    #[strategy = (1_usize..5).prop_filter_map("positive concurrency", NonZero::new)] bound: NonZero<usize>,
) {
    let named = |position: usize| Resource::Network(position.to_string());
    let needed = |position: usize, needs: &[Index]| needs.iter().filter(|_| position > 0).map(|need| named(need.index(position))).collect::<BTreeSet<_>>();
    let steps = drawn.iter().enumerate().rev().map(|(position, (needs, ..))| {
        let change = Change::Remove(Removal::Network { name: position.to_string(), id: String::new() });
        Step { resources: nev![named(position)], change, needs: needed(position, needs), .. }
    });
    let (running, ended) = (RefCell::new(BTreeSet::new()), RefCell::new(BTreeSet::new()));
    let applying = Plan { steps: steps.collect() }.execute(bound, async |step: Step| {
        let resource = step.resources.first().clone();
        let planned = resource.name().parse::<usize>().ok().and_then(|position| Some((position, drawn.get(position)?)));
        let (position, (needs, fails, pauses)) = planned.ok_or_else(|| NEVec::new("a step nobody planned"))?;
        needed(position, needs).is_subset(&ended.borrow()).ok_or_else(|| NEVec::new("a step before what it needs"))?;
        (running.borrow_mut().insert(resource.clone()) && !ended.borrow().contains(&resource)).ok_or_else(|| NEVec::new("a step that runs twice"))?;
        (running.borrow().len() <= bound.get()).ok_or_else(|| NEVec::new("more steps at once than the bound"))?;
        for _ in 0..*pauses {
            yield_now().await;
        }
        running.borrow_mut().remove(&resource);
        ended.borrow_mut().insert(resource);
        (!fails).then(|| vec![String::new()]).ok_or_else(|| NEVec::new("drawn"))
    });
    let Applied { completed, failed, withheld } = Builder::new_current_thread().build()?.block_on(applying);
    prop_assert!(failed.iter().all(|(_, failure)| *failure == "drawn"), "{failed:?}");
    for (position, (needs, fails, _)) in drawn.iter().enumerate() {
        let resource = named(position);
        let unmet = needed(position, needs).into_iter().filter(|need| !completed.contains_key(need)).collect::<BTreeSet<_>>();
        let outcome = (completed.contains_key(&resource), failed.iter().any(|(held, _)| *held == resource), withheld.get(&resource).cloned().unwrap_or_default());
        prop_assert_eq!(outcome, (unmet.is_empty() && !fails, unmet.is_empty() && *fails, unmet), "{}", resource);
    }
}
