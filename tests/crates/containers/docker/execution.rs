use core::cell::RefCell;
use core::num::NonZero;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::Index;
use tokio::runtime::Builder;
use tokio::task::yield_now;
use zirbana_docker::projects::plan::{Change, Plan, Progress, Resource, Step};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_failed_step_withholds_its_dependents_alone_and_the_bound_holds(
    #[strategy = vec((vec(any::<Index>(), 0..4), weighted(0.25), 0_usize..4), 4..12)] drawn: Vec<(Vec<Index>, bool, usize)>,
    #[strategy = 1_usize..5] bound: usize,
) {
    let named = |position: usize| Resource::Container(position.to_string());
    let edges = drawn.iter().enumerate().map(|(position, (needs, ..))| (named(position), needs.iter().filter(|_| position > 0).map(|need| named(need.index(position))).collect::<BTreeSet<_>>()));
    let edges = edges.collect::<Vec<_>>();
    let steps = edges.iter().rev().map(|(resource, needs)| Step { change: Change::Remove { resource: resource.clone(), id: resource.name().to_owned() }, needs: needs.clone() });
    let log = RefCell::new(Vec::new());
    let applying = Plan { steps: steps.collect() }.execute(NonZero::new(bound).unwrap_or(NonZero::<usize>::MIN), async |change: Change| {
        let resource = change.resources().first().clone();
        let (_, fails, pauses) = resource.name().parse::<usize>().ok().and_then(|position| drawn.get(position)).ok_or_else(|| NEVec::new(()))?;
        log.borrow_mut().push((resource.clone(), true));
        for _ in 0..*pauses {
            yield_now().await;
        }
        log.borrow_mut().push((resource, false));
        if *fails { Err(NEVec::new(())) } else { Ok(vec![String::new()]) }
    });
    let Progress { completed, failed, withheld } = Builder::new_current_thread().build()?.block_on(applying);
    let log = log.into_inner();
    let turns = |wanted: &Resource, begins: bool| log.iter().enumerate().filter(|(_, held)| *held == &(wanted.clone(), begins)).map(|(turn, _)| turn).collect::<Vec<_>>();
    for ((resource, needs), (_, fails, _)) in edges.iter().zip(&drawn) {
        let unmet = needs.iter().filter(|need| !completed.contains_key(*need)).cloned().collect::<BTreeSet<_>>();
        let is_met = unmet.is_empty();
        let ended = (completed.contains_key(resource), failed.iter().any(|(held, ())| held == resource), withheld.get(resource).cloned());
        prop_assert_eq!(ended, (is_met && !fails, is_met && *fails, (!is_met).then_some(unmet)), "{}", resource);
        let began = turns(resource, true);
        prop_assert_eq!(began.len(), usize::from(is_met), "{} runs once", resource);
        for turn in began {
            prop_assert!(needs.iter().flat_map(|need| turns(need, false)).all(|earlier| earlier < turn), "{} before what it needs in {:?}", resource, log);
            let busy = log.iter().take(turn + 1).filter(|(_, begins)| *begins).count() - log.iter().take(turn + 1).filter(|(_, begins)| !begins).count();
            prop_assert!(busy <= bound, "{} at once in {:?}", busy, log);
        }
    }
}
