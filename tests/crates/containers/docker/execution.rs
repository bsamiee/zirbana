use core::{cell::RefCell, num::NonZero};
use std::collections::BTreeSet;

use itertools::Itertools;
use nonempty_collections::NEVec;
use proptest::prelude::{any, prop_assert, prop_assert_eq};
use proptest::{bool::weighted, collection::vec};
use proptest::{property_test, sample::Index};
use tokio::{runtime::Builder, task::yield_now};
use zirbana_docker::projects::plan::{Applied, Change, Plan, Removal, Step};
use zirbana_docker::{Namespace, Project, Resource};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn the_executor_limits_concurrency_and_withholds_only_dependents_of_failed_steps(
    #[strategy = vec((vec(any::<Index>(), 0..4), weighted(0.25), 0_usize..4), 4..12)] drawn: Vec<(Vec<Index>, bool, usize)>,
    #[strategy = (1_usize..5).prop_filter_map("positive concurrency", NonZero::new)] bound: NonZero<usize>,
) {
    let named = |position: usize| Resource::Network(position.to_string());
    let edges = drawn.iter().enumerate().map(|(position, (needs, ..))| (named(position), needs.iter().filter(|_| position > 0).map(|need| named(need.index(position))).collect::<BTreeSet<_>>()));
    let edges = edges.collect::<Vec<_>>();
    let steps = edges.iter().rev().map(|(resource, needs)| Step { change: Change::Remove(Removal::Network { name: resource.name().to_owned(), id: String::new() }), needs: needs.clone() });
    let log = RefCell::new(Vec::new());
    let applying = Plan { project: Project::new(Namespace::new("plan"), "shop"), steps: steps.collect() }.execute(bound, async |change: Change| {
        let resource = change.resources().first().clone();
        let (_, fails, pauses) = resource.name().parse::<usize>().ok().and_then(|position| drawn.get(position)).ok_or_else(|| NEVec::new(()))?;
        log.borrow_mut().push((resource.clone(), true));
        for _ in 0..*pauses {
            yield_now().await;
        }
        log.borrow_mut().push((resource, false));
        (!fails).then(|| vec![String::new()]).ok_or_else(|| NEVec::new(()))
    });
    let Applied { completed, failed, withheld } = Builder::new_current_thread().build()?.block_on(applying);
    let log = log.into_inner();
    let turns = |wanted: &Resource, begins| log.iter().positions(|(resource, start)| resource == wanted && *start == begins).collect::<Vec<_>>();
    for ((resource, needs), (_, fails, _)) in edges.iter().zip(&drawn) {
        let unmet = needs.iter().filter(|need| !completed.contains_key(*need)).cloned().collect::<BTreeSet<_>>();
        let is_met = unmet.is_empty();
        let ended = (completed.contains_key(resource), failed.iter().any(|(held, ())| held == resource), withheld.get(resource).cloned());
        prop_assert_eq!(ended, (is_met && !fails, is_met && *fails, (!is_met).then_some(unmet)), "{}", resource);
        let began = turns(resource, true);
        prop_assert_eq!(began.len(), usize::from(is_met), "{} runs once", resource);
        for turn in began {
            prop_assert!(needs.iter().flat_map(|need| turns(need, false)).all(|earlier| earlier < turn), "{} before what it needs in {:?}", resource, log);
            let events = log.iter().take(turn + 1);
            let starts = events.clone().filter(|(_, begins)| *begins).count();
            let busy = starts - (events.len() - starts);
            prop_assert!(busy <= bound.get(), "{} at once in {:?}", busy, log);
        }
    }
}
